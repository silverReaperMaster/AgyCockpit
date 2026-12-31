//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/bar_menu.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Win32 system tray icon registration/cleanup (`Shell_NotifyIconW`), single-use browser UI ticket launcher (`ShellExecuteW`), and right-click / `⚙` settings & multi-monitor placement popup menu.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{ptr, thread}, serde_json, crate::layout, crate::sse_client, crate::state_types, crate::platform::windows::{bar_actions, bar_window, tooltip, win32_ffi}
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Launch standalone browser views strictly via ephemeral `/api/cockpit/ui_ticket` URLs (never exposing `auth.token` in browser history) and persist `hud_enabled = false` synchronously before `DestroyWindow` on explicit Quit.
//!    - Never:     Never leak `HMENU` handles or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `TRAY_ICON_ID`, `register_tray_icon`, `remove_tray_icon`, `open_browser_view`, and `show_hud_context_menu`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::ptr::{null, null_mut};

use serde_json::json;

use crate::layout::{BAR_WIDTH, COLLAPSED_HEIGHT, clamp_bar_fully_visible, scale_px};
use crate::sse_client::{
    current_server_port, fire_config_op, fire_focus_op, fire_hud_position, http_request,
    request_ui_launch_url, stage_and_fire_hud_minimized, stage_local_hud_pos,
};
use crate::state_types::SharedHudState;

use super::bar_actions::{BAR_UI, enumerate_monitors, query_nearest_work_rect};
use super::bar_window::{request_paint, sync_geometry_and_visibility};
use super::tooltip::hide_tooltip;
use super::win32_ffi::{
    AppendMenuW, CreatePopupMenu, DWORD, DestroyMenu, DestroyWindow, GetCursorPos, HICON, HWND,
    LPARAM, MF_CHECKED, MF_SEPARATOR, MF_STRING, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, POINT, PostMessageW, SW_SHOW, SetForegroundWindow,
    Shell_NotifyIconW, ShellExecuteW, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN,
    TPM_RIGHTBUTTON, TrackPopupMenu, UINT, WM_APP_REFRESH, WM_APP_TRAY, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, to_wide,
};

const TRAY_ICON_ID: UINT = 1;

pub fn register_tray_icon(hwnd: HWND, icon: HICON) {
    // SAFETY: `NOTIFYICONDATAW` is zero-initialized with exact Win64 ABI size (`cbSize`) and bounded 127-char UTF-16 `szTip`.
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as DWORD;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = icon;
        let tip = "AgyCockpit HUD (Left-click: Expand/Collapse • Right-click: Menu)";
        for (dst, code) in nid.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
            *dst = code;
        }
        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    // SAFETY: Removes tray icon `(hwnd, TRAY_ICON_ID)` via zero-initialized `NOTIFYICONDATAW`.
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as DWORD;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn handle_tray_callback(hwnd: HWND, lparam: LPARAM) {
    let ev = (lparam & 0xFFFF) as UINT;
    if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
        let mut reenable_shared = None;
        let mut next_min_opt: Option<(SharedHudState, bool)> = None;
        if let Ok(mut ui) = BAR_UI.lock() {
            if ui.user_hidden {
                ui.user_hidden = false;
            } else if !ui.visible {
                ui.minimized = false;
                reenable_shared = ui.shared.clone();
            } else {
                ui.minimized = !ui.minimized;
                if ui.minimized {
                    ui.drawer.active.close();
                    ui.drawer.active_window_dropdown_open = false;
                    if let Some(ask_ui) = ui.ask_ui.as_mut() {
                        ask_ui.expanded = false;
                    }
                }
                if let Some(sh) = ui.shared.clone() {
                    next_min_opt = Some((sh, ui.minimized));
                }
            }
            ui.hover_idx = None;
        }
        if let Some(shared) = reenable_shared {
            fire_focus_op(
                shared,
                hwnd as usize,
                json!({ "op": "set_hud", "hud_enabled": true }),
                "",
            );
        }
        if let Some((sh, m)) = next_min_opt {
            stage_and_fire_hud_minimized(sh, hwnd as usize, m);
        }
        sync_geometry_and_visibility(hwnd, true);
    } else if ev == WM_RBUTTONUP {
        show_hud_context_menu(hwnd, true, None);
    }
}

pub fn open_browser_view(hwnd: HWND, shared_opt: Option<SharedHudState>, view: &'static str) {
    let hwnd_bits = hwnd as usize;
    std::thread::spawn(move || match request_ui_launch_url(view) {
        Ok(url) => {
            let op = to_wide("open");
            let target = to_wide(&url);
            // SAFETY: `url` is validated by `request_ui_launch_url` to start with `http://127.0.0.1:` or `http://localhost:`; `op` and `target` are NUL-terminated UTF-16 strings.
            unsafe {
                let _ = ShellExecuteW(
                    null_mut(),
                    op.as_ptr(),
                    target.as_ptr(),
                    null(),
                    null(),
                    SW_SHOW,
                );
            }
        }
        Err(_) => {
            if let Some(sh) = shared_opt
                && let Ok(mut g) = sh.lock()
            {
                g.last_feedback = format!("⚠ AgyCockpit :{} offline", current_server_port());
                g.feedback_until_tick = 3;
            }
            // SAFETY: `PostMessageW` is thread-safe across worker threads.
            unsafe {
                let _ = PostMessageW(hwnd_bits as HWND, WM_APP_REFRESH, 0, 0);
            }
        }
    });
}

pub fn show_hud_context_menu(hwnd: HWND, from_tray: bool, anchor: Option<(i32, i32)>) {
    const CMD_BRING_HERE: usize = 1001;
    const CMD_COMPACT: usize = 1002;
    const CMD_OPEN_TODOS: usize = 1003;
    const CMD_HIDE_HUD: usize = 1004;
    const CMD_QUIT_HUD: usize = 1005;
    const CMD_CLEAR_FOCUS: usize = 1006;
    const CMD_TOGGLE_AUTO_ARCHIVE: usize = 1007;
    const CMD_TOGGLE_CLOSE_TRIAGE: usize = 1008;
    const CMD_OPEN_WEB_RADAR: usize = 1010;
    const CMD_OPEN_WEB_PROJECTS: usize = 1011;
    const CMD_OPEN_WEB_TODOS: usize = 1012;
    const CMD_OPEN_WEB_SETTINGS: usize = 1013;
    const CMD_MOVE_MON_BASE: usize = 1100;

    let monitors = enumerate_monitors();
    let (
        is_mini,
        is_hidden,
        todos_path,
        focus_text,
        auto_archive,
        close_triage,
        shared_opt,
        dpi,
    ) = BAR_UI
        .lock()
        .ok()
        .map(|ui| {
            let (tp, ft, aa, ct) = ui
                .shared
                .as_ref()
                .and_then(|s| {
                    s.lock().ok().map(|g| {
                        (
                            g.snapshot.todos.todos_path.clone(),
                            g.snapshot.focus.focus_text.clone(),
                            g.snapshot.focus.auto_archive_done,
                            g.snapshot.focus.close_triage_enabled,
                        )
                    })
                })
                .unwrap_or_default();
            (
                ui.minimized,
                ui.user_hidden,
                tp,
                ft,
                aa,
                ct,
                ui.shared.clone(),
                ui.cur_dpi,
            )
        })
        .unwrap_or((
            false,
            false,
            String::new(),
            String::new(),
            false,
            false,
            None,
            96,
        ));

    // SAFETY: Builds transient Win32 popup menu on the UI thread, runs synchronous `TPM_RETURNCMD` modal selection, and always calls `DestroyMenu(menu)` before returning.
    let cmd = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_WEB_RADAR,
            to_wide("Open Attention Radar (Browser)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_WEB_PROJECTS,
            to_wide("Open Projects Switchboard (Browser)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_WEB_TODOS,
            to_wide("Open Todos Workspace (Browser)").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_WEB_SETTINGS,
            to_wide("Open Cockpit Settings… (Browser)").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        if !focus_text.trim().is_empty() {
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_CLEAR_FOCUS,
                to_wide("Clear Pinned Focus").as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        let aa_flags = if auto_archive {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(
            menu,
            aa_flags,
            CMD_TOGGLE_AUTO_ARCHIVE,
            to_wide("Auto-Archive ✓[DONE] Chats (>5h)").as_ptr(),
        );
        let ct_flags = if close_triage {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(
            menu,
            ct_flags,
            CMD_TOGGLE_CLOSE_TRIAGE,
            to_wide("4h Idle Close-Triage Prompt").as_ptr(),
        );
        if !todos_path.trim().is_empty() {
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_OPEN_TODOS,
                to_wide("Open TODOS.md").as_ptr(),
            );
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let compact_flags = if is_mini {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(
            menu,
            compact_flags,
            CMD_COMPACT,
            to_wide("Compact Pill Mode").as_ptr(),
        );
        if from_tray {
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_BRING_HERE,
                to_wide("Bring HUD Here").as_ptr(),
            );
        }
        for (i, &(_work, is_pri)) in monitors.iter().take(6).enumerate() {
            let label = if is_pri {
                format!("Move to Monitor {} (Primary)", i + 1)
            } else {
                format!("Move to Monitor {}", i + 1)
            };
            AppendMenuW(
                menu,
                MF_STRING,
                CMD_MOVE_MON_BASE + i,
                to_wide(&label).as_ptr(),
            );
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let hide_lbl = if is_hidden {
            "Show HUD Bar"
        } else {
            "Hide Bar (Keep Tray Icon)"
        };
        AppendMenuW(menu, MF_STRING, CMD_HIDE_HUD, to_wide(hide_lbl).as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_QUIT_HUD, to_wide("Quit HUD").as_ptr());

        let (px, py) = anchor.unwrap_or_else(|| {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            (pt.x, pt.y)
        });
        let align_flags = if from_tray {
            TPM_BOTTOMALIGN
        } else if anchor.is_some() {
            TPM_RIGHTALIGN
        } else {
            0
        };
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | align_flags,
            px,
            py,
            0,
            hwnd,
            null(),
        ) as usize;
        let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
        let _ = DestroyMenu(menu);
        picked
    };

    let cur_width = BAR_UI
        .lock()
        .ok()
        .map(|ui| ui.cur_width.clamp(580, BAR_WIDTH))
        .unwrap_or(BAR_WIDTH);
    let bar_px_w = scale_px(cur_width, dpi);
    let bar_px_h = scale_px(COLLAPSED_HEIGHT, dpi);
    match cmd {
        CMD_OPEN_WEB_RADAR => open_browser_view(hwnd, shared_opt, "radar"),
        CMD_OPEN_WEB_PROJECTS => open_browser_view(hwnd, shared_opt, "projects"),
        CMD_OPEN_WEB_TODOS => open_browser_view(hwnd, shared_opt, "todos"),
        CMD_OPEN_WEB_SETTINGS => open_browser_view(hwnd, shared_opt, "settings"),
        CMD_CLEAR_FOCUS => {
            if let Some(shared) = shared_opt {
                if let Ok(mut g) = shared.lock() {
                    g.snapshot.focus.focus_text.clear();
                    g.snapshot.focus.focus_project.clear();
                    g.snapshot.focus.focus_started_ms = 0;
                    g.snapshot.focus.focus_elapsed_mins = 0;
                }
                fire_focus_op(
                    shared,
                    hwnd as usize,
                    json!({ "op": "clear_focus" }),
                    "✓ Cleared pinned focus",
                );
                request_paint(hwnd, true);
            }
        }
        CMD_TOGGLE_AUTO_ARCHIVE => {
            if let Some(shared) = shared_opt {
                let next = !auto_archive;
                if let Ok(mut g) = shared.lock() {
                    g.snapshot.focus.auto_archive_done = next;
                }
                fire_config_op(
                    shared,
                    hwnd as usize,
                    json!({ "auto_archive_done": next }),
                    if next {
                        "✓ Auto-archive DONE (>5h): ON"
                    } else {
                        "Auto-archive DONE (>5h): OFF"
                    },
                );
                request_paint(hwnd, true);
            }
        }
        CMD_TOGGLE_CLOSE_TRIAGE => {
            if let Some(shared) = shared_opt {
                let next = !close_triage;
                if let Ok(mut g) = shared.lock() {
                    g.snapshot.focus.close_triage_enabled = next;
                }
                fire_config_op(
                    shared,
                    hwnd as usize,
                    json!({ "close_triage_enabled": next }),
                    if next {
                        "✓ 4h Idle Close-Triage: ON"
                    } else {
                        "4h Idle Close-Triage: OFF"
                    },
                );
                request_paint(hwnd, true);
            }
        }
        CMD_BRING_HERE => {
            let mut pt = POINT::default();
            // SAFETY: `pt` is a stack-allocated `POINT` out-parameter.
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            if let Some(work) = query_nearest_work_rect(pt.x, pt.y, 1, 1) {
                let (nx, ny) = clamp_bar_fully_visible(
                    pt.x - bar_px_w / 2,
                    work.top + scale_px(36, dpi),
                    bar_px_w,
                    bar_px_h,
                    work,
                );
                if let Ok(mut ui) = BAR_UI.lock() {
                    ui.minimized = false;
                    ui.hover_idx = None;
                }
                if let Some(shared) = shared_opt {
                    let seq = stage_local_hud_pos(&shared, nx, ny);
                    fire_hud_position(shared, hwnd as usize, seq, nx, ny);
                }
                sync_geometry_and_visibility(hwnd, true);
            }
        }
        c if (CMD_MOVE_MON_BASE..CMD_MOVE_MON_BASE + monitors.len()).contains(&c) => {
            let idx = c - CMD_MOVE_MON_BASE;
            let (work, is_pri) = monitors[idx];
            let margin = scale_px(16, dpi);
            let top_off = scale_px(36, dpi);
            let raw_x = if is_pri {
                work.right - bar_px_w - margin
            } else {
                work.left + margin
            };
            let (nx, ny) =
                clamp_bar_fully_visible(raw_x, work.top + top_off, bar_px_w, bar_px_h, work);
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.minimized = false;
                ui.hover_idx = None;
            }
            if let Some(shared) = shared_opt {
                let seq = stage_local_hud_pos(&shared, nx, ny);
                fire_hud_position(shared, hwnd as usize, seq, nx, ny);
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        CMD_COMPACT => {
            let next_min = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    ui.user_hidden = false;
                    ui.minimized = !ui.minimized;
                    if ui.minimized {
                        ui.drawer.active.close();
                        ui.drawer.active_window_dropdown_open = false;
                    }
                    ui.hover_idx = None;
                    ui.minimized
                })
                .unwrap_or(false);
            if let Some(shared) = shared_opt {
                stage_and_fire_hud_minimized(shared, hwnd as usize, next_min);
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        CMD_OPEN_TODOS => {
            let op = to_wide("open");
            let file = to_wide(todos_path.trim());
            // SAFETY: Opens user-configured local `TODOS.md` file via default editor association.
            unsafe {
                let _ = ShellExecuteW(
                    null_mut(),
                    op.as_ptr(),
                    file.as_ptr(),
                    null(),
                    null(),
                    SW_SHOW,
                );
            }
        }
        CMD_HIDE_HUD => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.user_hidden = !ui.user_hidden;
                ui.hover_idx = None;
            }
            hide_tooltip();
            sync_geometry_and_visibility(hwnd, true);
        }
        CMD_QUIT_HUD => {
            let _ = http_request(
                "POST",
                "/api/cockpit/focus",
                Some(&json!({ "op": "set_hud", "hud_enabled": false })),
            );
            // SAFETY: Destroys `hwnd` on the UI thread, triggering `WM_DESTROY` -> `PostQuitMessage(0)`.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;

    #[test]
    fn notifyicondataw_matches_win64_abi_size() {
        assert_eq!(std::mem::size_of::<NOTIFYICONDATAW>(), 976);
    }
}
