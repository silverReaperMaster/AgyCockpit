//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/bar_window.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Win32 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE` window lifecycle, `MA_NOACTIVATE` `WndProc`, Direct2D frame presentation, and `0 Hz` idle / `5 Hz` passive refresh coalescing.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{cell::RefCell, ptr, sync::atomic, time::Instant}, serde_json, crate::{bar_paint, hud_actions, layout, sse_client, state_types}, crate::platform::windows::*
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Enforce `WS_EX_NOACTIVATE` + `WM_MOUSEACTIVATE => MA_NOACTIVATE` + `SWP_NOACTIVATE` so Monitor-1 apps and games never lose focus, and coalesce passive repaints through `RefreshGate` (`0 Hz` when idle).
//!    - Never:     Never activate the main HUD window or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      Thread-local `D2D_RENDERER` & `REFRESH_GATE`, `APP_ICON`, `TASKBAR_CREATED_MSG`, `create_hud_bar_window`, `request_paint`, and `hud_bar_wndproc`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use crate::bar_paint::paint_hud_frame;
use crate::hud_actions::tooltip_for_action;
use crate::layout::{
    BAR_WIDTH, COLLAPSED_HEIGHT, DEFAULT_PASSIVE_INTERVAL, MINI_BAR_WIDTH, RefreshGate, SHADOW_PAD,
    clamp_bar_drag_grab, compute_default_hud_pos, is_bar_visible_on_any_monitor, scale_px,
    unscale_px,
};
use crate::sse_client::stage_local_hud_pos;
use crate::state_types::SharedHudState;

use super::bar_actions::{
    BAR_UI, DragState, TIMER_ID_COALESCE, TIMER_ID_TICK, TIMER_ID_TOOLTIP,
    clamp_to_visible_monitor, clamp_to_visible_monitor_dpi, compute_target_window_height,
    compute_window_rect_for_state, dispatch_click, enumerate_monitors, finish_drag_if_any,
    get_window_dpi, query_nearest_work_rect, scroll_hud_by, sync_ask_ui_for_snapshot,
    sync_feedback_timer,
};
use super::bar_menu::{
    handle_tray_callback, register_tray_icon, remove_tray_icon, show_hud_context_menu,
};
use super::d2d_renderer::D2DRenderer;
use super::tooltip::{hide_tooltip, show_tooltip_at};
use super::win32_ffi::{
    BeginPaint, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DWORD, DefWindowProcW, DestroyWindow,
    EndPaint, GetClientRect, GetCursorPos, HICON, HINSTANCE, HTCLIENT, HWND, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_SIZEALL, IDI_APPLICATION, InvalidateRect, KillTimer, LPARAM, LRESULT,
    LoadCursorW, LoadIconW, MA_NOACTIVATE, PAINTSTRUCT, POINT, PostQuitMessage, RECT,
    RegisterClassExW, RegisterWindowMessageW, ReleaseCapture, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SetCapture, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UINT, UpdateWindow, WM_APP_HOTSWAP, WM_APP_QUIT,
    WM_APP_REFRESH, WM_APP_TRAY, WM_CAPTURECHANGED, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSELEAVE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WPARAM,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE, to_wide,
};

thread_local! {
    static D2D_RENDERER: RefCell<Option<D2DRenderer>> = const { RefCell::new(None) };
    static REFRESH_GATE: RefCell<RefreshGate> = RefCell::new(RefreshGate::new(DEFAULT_PASSIVE_INTERVAL));
}

static APP_ICON: AtomicUsize = AtomicUsize::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

pub fn request_paint(hwnd: HWND, interactive: bool) {
    let delay = REFRESH_GATE.with(|cell| {
        let mut gate = cell.borrow_mut();
        gate.mark_dirty();
        gate.next_paint_delay_ms(Instant::now(), interactive)
    });
    // SAFETY: Invalidates `hwnd` immediately for interactive/unthrottled paints or schedules a one-shot coalescing timer (`5 Hz` passive ceiling).
    unsafe {
        match delay {
            None => {
                let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                let _ = InvalidateRect(hwnd, null(), 0);
            }
            Some(ms) => {
                SetTimer(hwnd, TIMER_ID_COALESCE, ms, null());
            }
        }
    }
}

pub fn create_hud_bar_window(hinstance: HINSTANCE, shared: SharedHudState) -> HWND {
    let (pos_configured, raw_x, raw_y, init_min) = shared
        .lock()
        .map(|g| {
            (
                g.snapshot.focus.hud_pos_configured,
                g.snapshot.focus.hud_x,
                g.snapshot.focus.hud_y,
                g.snapshot.focus.hud_minimized,
            )
        })
        .unwrap_or((false, 0, 0, false));
    let monitors = enumerate_monitors();
    let (init_x, init_y) = if pos_configured
        && is_bar_visible_on_any_monitor(raw_x, raw_y, BAR_WIDTH, COLLAPSED_HEIGHT, &monitors)
    {
        clamp_to_visible_monitor(raw_x, raw_y)
    } else {
        compute_default_hud_pos(&monitors, BAR_WIDTH, COLLAPSED_HEIGHT, 96)
    };

    if let Ok(mut g) = BAR_UI.lock() {
        g.shared = Some(shared);
        g.minimized = init_min;
        g.cur_x = init_x;
        g.cur_y = init_y;
        g.cur_dpi = 96;
    }

    // SAFETY: Registers `AgyCockpitMonitor2HudClass`, creates `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE` overlay window, attaches DirectComposition/D2D renderer, and shows with `SW_SHOWNOACTIVATE`.
    unsafe {
        let cls_name = to_wide("AgyCockpitMonitor2HudClass");
        let loaded_icon = LoadIconW(hinstance, std::ptr::without_provenance::<u16>(1));
        let app_icon = if loaded_icon.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            loaded_icon
        };
        let taskbar_msg = RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr());
        APP_ICON.store(app_icon as usize, Ordering::Release);
        TASKBAR_CREATED_MSG.store(taskbar_msg, Ordering::Release);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hud_bar_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: app_icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: app_icon,
        };
        RegisterClassExW(&wc);

        let title = to_wide("AgyCockpit Desktop HUD");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            init_x - SHADOW_PAD,
            init_y - SHADOW_PAD,
            BAR_WIDTH + SHADOW_PAD * 2,
            COLLAPSED_HEIGHT + SHADOW_PAD * 2,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if !hwnd.is_null() {
            let dpi = get_window_dpi(hwnd);
            let pad_px = scale_px(SHADOW_PAD, dpi);
            let bar_px_w = scale_px(BAR_WIDTH, dpi);
            let bar_px_h = scale_px(COLLAPSED_HEIGHT, dpi);
            let (dpi_x, dpi_y) = if pos_configured
                && is_bar_visible_on_any_monitor(raw_x, raw_y, bar_px_w, bar_px_h, &monitors)
            {
                clamp_to_visible_monitor_dpi(raw_x, raw_y, bar_px_w, bar_px_h, dpi)
            } else {
                compute_default_hud_pos(&monitors, bar_px_w, bar_px_h, dpi)
            };
            if let Ok(mut g) = BAR_UI.lock() {
                g.cur_dpi = dpi;
                g.cur_x = dpi_x;
                g.cur_y = dpi_y;
            }
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                dpi_x - pad_px,
                dpi_y - pad_px,
                bar_px_w + pad_px * 2,
                bar_px_h + pad_px * 2,
                SWP_NOACTIVATE,
            );
            if let Ok(renderer) = D2DRenderer::new(hwnd) {
                D2D_RENDERER.with(|cell| {
                    *cell.borrow_mut() = Some(renderer);
                });
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            register_tray_icon(hwnd, app_icon);
            request_paint(hwnd, true);
        }
        hwnd
    }
}

pub fn sync_geometry_and_visibility(hwnd: HWND, interactive: bool) {
    let Ok(mut ui) = BAR_UI.lock() else {
        return;
    };
    let Some(shared) = ui.shared.clone() else {
        return;
    };
    let Ok(st) = shared.lock() else {
        return;
    };
    let dpi = get_window_dpi(hwnd);
    ui.cur_dpi = dpi;
    if st.pending_hud_minimized.is_none() && st.connected && ui.drag.is_none() {
        ui.minimized = st.snapshot.focus.hud_minimized;
    }
    let ask_ui = sync_ask_ui_for_snapshot(&mut ui, &st);
    let should_show = !ui.user_hidden && (st.snapshot.focus.hud_enabled || !st.connected);
    let (mut next_x, mut next_y, target_w) = if ui.drag.is_some() {
        (ui.cur_x, ui.cur_y, ui.cur_width)
    } else {
        compute_window_rect_for_state(
            st.snapshot.focus.hud_x,
            st.snapshot.focus.hud_y,
            st.snapshot.focus.hud_pos_configured,
            ui.minimized,
            dpi,
        )
    };
    let target_h = compute_target_window_height(
        &st,
        ui.minimized,
        ui.drawer,
        &ui.expanded_active_children,
        &ask_ui,
        target_w,
    );
    drop(st);

    let target_px_w = scale_px(target_w, dpi);
    let target_px_h = scale_px(target_h, dpi);
    let pad_px = scale_px(SHADOW_PAD, dpi);

    if !ui.minimized
        && target_h > COLLAPSED_HEIGHT
        && ui.drag.is_none()
        && let Some(work) =
            query_nearest_work_rect(next_x, next_y, target_px_w, scale_px(COLLAPSED_HEIGHT, dpi))
        && next_y + target_px_h > work.bottom
    {
        next_y = (work.bottom - target_px_h).max(work.top);
        let (cx, _) = clamp_bar_drag_grab(next_x, next_y, target_px_w, target_px_h, dpi, work);
        next_x = cx;
    }

    let show_cmd = if should_show != ui.visible {
        ui.visible = should_show;
        Some(if should_show {
            SW_SHOWNOACTIVATE
        } else {
            SW_HIDE
        })
    } else {
        None
    };
    let pos_update = if should_show
        && (target_w != ui.cur_width
            || target_h != ui.cur_height
            || next_x != ui.cur_x
            || next_y != ui.cur_y)
    {
        ui.cur_width = target_w;
        ui.cur_height = target_h;
        ui.cur_x = next_x;
        ui.cur_y = next_y;
        Some((next_x, next_y, target_px_w, target_px_h, pad_px))
    } else {
        None
    };
    drop(ui);

    // SAFETY: `BAR_UI` lock is dropped before `ShowWindow` / `SetWindowPos` (`SWP_NOACTIVATE`) so re-entrant `WndProc` messages cannot deadlock.
    unsafe {
        if let Some(cmd) = show_cmd {
            let _ = ShowWindow(hwnd, cmd);
        }
        if let Some((x, y, pw, ph, ppad)) = pos_update {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x - ppad,
                y - ppad,
                pw + ppad * 2,
                ph + ppad * 2,
                SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(hwnd, null(), 0);
            let _ = UpdateWindow(hwnd);
        }
    }
    if pos_update.is_none() {
        request_paint(hwnd, interactive);
    }
}

fn paint_hud(hwnd: HWND) {
    // SAFETY: `BeginPaint` and `EndPaint` validate the Win32 update region while Direct2D presents through the DirectComposition swapchain.
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    // SAFETY: Valid `hwnd` inside `WM_PAINT`.
    let _hdc = unsafe { BeginPaint(hwnd, &mut ps) };

    let mut client = RECT::default();
    // SAFETY: Queries physical client dimensions of `hwnd`.
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let phys_w = (client.right - client.left).max(1) as u32;
    let phys_h = (client.bottom - client.top).max(1) as u32;
    let dpi = get_window_dpi(hwnd);
    let client_dip = RECT {
        left: 0,
        top: 0,
        right: unscale_px(phys_w as i32, dpi).max(1),
        bottom: unscale_px(phys_h as i32, dpi).max(1),
    };

    let (
        state_snap,
        hover_idx,
        minimized,
        drawer,
        selected_active_chat,
        expanded_active_children,
        ask_ui,
    ) = {
        let Ok(ui) = BAR_UI.lock() else {
            // SAFETY: Always balance `BeginPaint` with `EndPaint` before early return.
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            return;
        };
        let snap = ui
            .shared
            .as_ref()
            .and_then(|s| s.lock().ok().map(|g| g.clone()))
            .unwrap_or_default();
        (
            snap,
            ui.hover_idx,
            ui.minimized,
            ui.drawer,
            ui.selected_active_chat.clone(),
            ui.expanded_active_children.clone(),
            ui.ask_ui.clone().unwrap_or_default(),
        )
    };

    let new_hits = D2D_RENDERER.with(|cell| {
        let mut opt = cell.borrow_mut();
        if opt.is_none()
            && let Ok(r) = D2DRenderer::new(hwnd)
        {
            *opt = Some(r);
        }
        if let Some(renderer) = opt.as_mut() {
            renderer
                .render_frame(phys_w, phys_h, dpi as f32, |canvas| {
                    paint_hud_frame(
                        canvas,
                        client_dip,
                        &state_snap,
                        minimized,
                        drawer,
                        selected_active_chat.as_deref(),
                        &expanded_active_children,
                        &ask_ui,
                        hover_idx,
                    )
                })
                .ok()
        } else {
            None
        }
    });

    // SAFETY: Balances `BeginPaint(hwnd, &mut ps)`.
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }

    REFRESH_GATE.with(|cell| {
        cell.borrow_mut().record_present(Instant::now());
    });

    if let Some(hits) = new_hits
        && let Ok(mut ui) = BAR_UI.lock()
    {
        ui.hit_boxes = hits;
    }
}

pub unsafe extern "system" fn hud_bar_wndproc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) == HTCLIENT {
                let over_btn = BAR_UI
                    .lock()
                    .map(|ui| ui.drag.is_none() && ui.hover_idx.is_some())
                    .unwrap_or(false);
                // SAFETY: Loads standard shared system cursor (`IDC_HAND` or `IDC_SIZEALL`).
                unsafe {
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if over_btn { IDC_HAND } else { IDC_SIZEALL },
                    ));
                }
                return 1;
            }
            // SAFETY: Delegates non-client cursor handling to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_hud(hwnd);
            0
        }
        WM_APP_REFRESH => {
            if let Some(shared) = BAR_UI.lock().ok().and_then(|ui| ui.shared.clone()) {
                sync_feedback_timer(hwnd, &shared);
            }
            sync_geometry_and_visibility(hwnd, false);
            0
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam >> 16) & 0xFFFF) as u32;
            if new_dpi >= 72
                && let Ok(mut ui) = BAR_UI.lock()
            {
                ui.cur_dpi = new_dpi;
            }
            sync_geometry_and_visibility(hwnd, true);
            0
        }
        WM_DISPLAYCHANGE => {
            sync_geometry_and_visibility(hwnd, false);
            0
        }
        WM_APP_HOTSWAP | WM_APP_QUIT => {
            // SAFETY: Destroys `hwnd` on the owning UI thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            0
        }
        WM_MOUSEWHEEL => {
            let wheel_delta = ((wparam >> 16) & 0xFFFF) as i16;
            if wheel_delta > 0 {
                scroll_hud_by(hwnd, -2);
            } else if wheel_delta < 0 {
                scroll_hud_by(hwnd, 2);
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_ID_COALESCE {
                // SAFETY: Stops one-shot coalesce timer and invalidates `hwnd` for deferred repaint.
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                    let _ = InvalidateRect(hwnd, null(), 0);
                }
                return 0;
            }
            if wparam == TIMER_ID_TOOLTIP {
                // SAFETY: Stops one-shot hover tooltip delay timer.
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
                }
                let tip_info = BAR_UI.lock().ok().and_then(|ui| {
                    let idx = ui.hover_idx?;
                    let hb = ui.hit_boxes.get(idx)?;
                    let txt = tooltip_for_action(&hb.action);
                    if txt.is_empty() || ui.drag.is_some() || ui.user_hidden {
                        return None;
                    }
                    let pad = scale_px(SHADOW_PAD, ui.cur_dpi);
                    let win_left = ui.cur_x - pad;
                    let win_top = ui.cur_y - pad;
                    let ax = win_left + scale_px((hb.rect.left + hb.rect.right) / 2, ui.cur_dpi);
                    let abot = win_top + scale_px(hb.rect.bottom, ui.cur_dpi);
                    let atop = win_top + scale_px(hb.rect.top, ui.cur_dpi);
                    Some((ax, abot, atop, ui.cur_dpi, txt))
                });
                if let Some((ax, abot, atop, dpi, txt)) = tip_info {
                    show_tooltip_at(ax, abot, atop, dpi, txt);
                }
                return 0;
            }
            let mut should_repaint = false;
            let mut kill_tick = true;
            if let Ok(ui) = BAR_UI.lock()
                && let Some(shared) = &ui.shared
                && let Ok(mut st) = shared.lock()
                && st.feedback_until_tick > 0
            {
                st.feedback_until_tick -= 1;
                if st.feedback_until_tick == 0 {
                    st.last_feedback.clear();
                    should_repaint = true;
                } else {
                    kill_tick = false;
                }
            }
            if kill_tick {
                // SAFETY: Cancels feedback tick timer once transient toast expires (`0 Hz` idle invariant).
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ID_TICK);
                }
            }
            if should_repaint {
                request_paint(hwnd, false);
            }
            0
        }
        WM_APP_TRAY => {
            handle_tray_callback(hwnd, lparam);
            0
        }
        WM_RBUTTONUP => {
            hide_tooltip();
            // SAFETY: Cancels tooltip timer and releases mouse capture if a drag was interrupted by right-click.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let had_drag = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    let dragging = ui.drag.take().is_some();
                    ui.pressed_action = None;
                    dragging
                })
                .unwrap_or(false);
            if had_drag {
                // SAFETY: Releases mouse capture owned by this UI thread.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            show_hud_context_menu(hwnd, false, None);
            0
        }
        WM_LBUTTONDOWN => {
            let dpi = get_window_dpi(hwnd);
            let x = unscale_px((lparam & 0xFFFF) as i16 as i32, dpi);
            let y = unscale_px(((lparam >> 16) & 0xFFFF) as i16 as i32, dpi);
            hide_tooltip();
            // SAFETY: Cancels tooltip timer on mouse down.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let mut need_capture = false;
            let mut repaint = false;
            let mut over_btn = false;
            if let Ok(mut ui) = BAR_UI.lock() {
                if let Some(hb) = ui.hit_boxes.iter().find(|hb| hb.rect.contains(x, y)) {
                    ui.pressed_action = Some(hb.action.clone());
                    ui.drag = None;
                    over_btn = true;
                    need_capture = true;
                } else {
                    ui.pressed_action = None;
                    let mut pt = POINT::default();
                    // SAFETY: Reads current screen cursor coordinates into stack `POINT`.
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                    }
                    ui.drag = Some(DragState {
                        start_cursor_x: pt.x,
                        start_cursor_y: pt.y,
                        start_win_x: ui.cur_x,
                        start_win_y: ui.cur_y,
                        moved: false,
                    });
                    if ui.hover_idx.is_some() {
                        ui.hover_idx = None;
                        repaint = true;
                    }
                    need_capture = true;
                }
            }
            if need_capture {
                // SAFETY: Captures pointer input to `hwnd` without activating the window (`WS_EX_NOACTIVATE`).
                unsafe {
                    SetCapture(hwnd);
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if over_btn { IDC_HAND } else { IDC_SIZEALL },
                    ));
                }
                if repaint {
                    request_paint(hwnd, true);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let dpi = get_window_dpi(hwnd);
            let x = unscale_px((lparam & 0xFFFF) as i16 as i32, dpi);
            let y = unscale_px(((lparam >> 16) & 0xFFFF) as i16 as i32, dpi);
            hide_tooltip();
            // SAFETY: Cancels pending hover tooltip timer while cursor moves.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let active_drag = BAR_UI.lock().ok().and_then(|ui| ui.drag);
            if let Some(mut drag) = active_drag {
                let mut pt = POINT::default();
                // SAFETY: Reads screen cursor coordinates into stack `POINT`.
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                let dx = pt.x - drag.start_cursor_x;
                let dy = pt.y - drag.start_cursor_y;
                if !drag.moved && (dx.abs() >= 3 || dy.abs() >= 3) {
                    drag.moved = true;
                }
                let move_target = if drag.moved {
                    Some((drag.start_win_x + dx, drag.start_win_y + dy))
                } else {
                    None
                };
                let (shared_opt, is_minimized, eff_w) = if let Ok(mut ui) = BAR_UI.lock() {
                    ui.drag = Some(drag);
                    if let Some((nx, ny)) = move_target {
                        ui.cur_x = nx;
                        ui.cur_y = ny;
                    }
                    (
                        ui.shared.clone(),
                        ui.minimized,
                        ui.cur_width.clamp(580, BAR_WIDTH),
                    )
                } else {
                    (None, false, BAR_WIDTH)
                };
                if let Some((nx, ny)) = move_target {
                    if let Some(shared) = shared_opt {
                        let mini_x_off = (eff_w - MINI_BAR_WIDTH).max(0);
                        let stored_x = if is_minimized {
                            nx - scale_px(mini_x_off, dpi)
                        } else {
                            nx
                        };
                        let _ = stage_local_hud_pos(&shared, stored_x, ny);
                    }
                    let pad_px = scale_px(SHADOW_PAD, dpi);
                    // SAFETY: Moves `hwnd` interactively with `SWP_NOSIZE | SWP_NOACTIVATE` after releasing `BAR_UI`.
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            nx - pad_px,
                            ny - pad_px,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
                // SAFETY: Updates cursor to drag four-way arrow.
                unsafe {
                    SetCursor(LoadCursorW(null_mut(), IDC_SIZEALL));
                }
                return 0;
            }

            let mut repaint = false;
            let mut over_btn = false;
            let mut need_track = false;
            let mut arm_tip = false;
            if let Ok(mut ui) = BAR_UI.lock() {
                if !ui.tracking_mouse {
                    ui.tracking_mouse = true;
                    need_track = true;
                }
                let next_hover = ui.hit_boxes.iter().position(|hb| hb.rect.contains(x, y));
                over_btn = next_hover.is_some();
                if next_hover != ui.hover_idx {
                    ui.hover_idx = next_hover;
                    repaint = true;
                    arm_tip = next_hover.is_some();
                }
            }
            // SAFETY: Arms 380 ms hover tooltip timer, requests `WM_MOUSELEAVE` tracking, and updates cursor.
            unsafe {
                if repaint {
                    hide_tooltip();
                    let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
                    if arm_tip {
                        SetTimer(hwnd, TIMER_ID_TOOLTIP, 380, null());
                    }
                }
                if need_track {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                SetCursor(LoadCursorW(
                    null_mut(),
                    if over_btn { IDC_HAND } else { IDC_SIZEALL },
                ));
            }
            if repaint {
                request_paint(hwnd, true);
            }
            0
        }
        WM_MOUSELEAVE => {
            hide_tooltip();
            // SAFETY: Cancels pending tooltip timer when pointer leaves window client area.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let mut repaint = false;
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.tracking_mouse = false;
                if ui.hover_idx.is_some() {
                    ui.hover_idx = None;
                    repaint = true;
                }
            }
            if repaint {
                request_paint(hwnd, true);
            }
            0
        }
        WM_LBUTTONUP => {
            let dpi = get_window_dpi(hwnd);
            let x = unscale_px((lparam & 0xFFFF) as i16 as i32, dpi);
            let y = unscale_px(((lparam >> 16) & 0xFFFF) as i16 as i32, dpi);
            hide_tooltip();
            // SAFETY: Cancels tooltip timer and releases pointer capture on button release.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
                let _ = ReleaseCapture();
            }
            let is_dragging = BAR_UI.lock().map(|ui| ui.drag.is_some()).unwrap_or(false);
            if is_dragging {
                finish_drag_if_any(hwnd);
                return 0;
            }
            let should_dispatch = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    let pressed = ui.pressed_action.take();
                    let released = ui
                        .hit_boxes
                        .iter()
                        .find(|hb| hb.rect.contains(x, y))
                        .map(|hb| hb.action.clone());
                    pressed.is_some() && pressed == released
                })
                .unwrap_or(false);
            if should_dispatch {
                dispatch_click(hwnd, x, y);
            }
            0
        }
        WM_CAPTURECHANGED => {
            finish_drag_if_any(hwnd);
            0
        }
        WM_DESTROY => {
            D2D_RENDERER.with(|cell| {
                *cell.borrow_mut() = None;
            });
            // SAFETY: Cleans up all active timers, hides tooltip, removes tray icon, and posts `WM_QUIT`.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TICK);
                let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            hide_tooltip();
            remove_tray_icon(hwnd);
            // SAFETY: Signals the UI thread's `GetMessageW` loop to exit cleanly.
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => {
            let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
            if taskbar_msg != 0 && msg == taskbar_msg {
                let icon = APP_ICON.load(Ordering::Acquire) as HICON;
                if !icon.is_null() {
                    register_tray_icon(hwnd, icon);
                    return 0;
                }
            }
            // SAFETY: Delegates unhandled messages to User32 `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}
