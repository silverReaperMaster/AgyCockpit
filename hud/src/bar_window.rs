//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/bar_window.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Desktop (`X=2576, Y=48`) Win32 `WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP` bar driven by Direct2D/DirectComposition with `0 Hz` idle / `5 Hz` passive refresh gating.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::json;

use crate::active_chats_drawer::{
    MAX_VISIBLE_ACTIVE_CHAT_ROWS, compute_active_chats_drawer_height, count_display_chat_rows,
};
use crate::bar_paint::{
    AskCardUiState, MAX_VISIBLE_TRIAGE_ROWS, compute_ask_card_height, paint_hud_frame,
};
use crate::burn_10m_drawer::compute_burn_10m_drawer_height;
use crate::d2d_renderer::D2DRenderer;
use crate::layout::{ActiveDrawer, DEFAULT_PASSIVE_INTERVAL, RefreshGate, SHADOW_PAD};
use crate::spark_popup::open_spark_at;
use crate::sse_client::{
    HudRuntimeState, SharedHudState, fire_ask_resolution, fire_close_triage_selected,
    fire_config_op, fire_focus_op, fire_hud_position, fire_set_active_chats_window, fire_todo_op,
    stage_and_fire_hud_minimized, stage_local_hud_pos,
};
use crate::todo_drawer::{
    HudAction, HudHitBox, MAX_VISIBLE_TODO_ROWS, TodoDrawerState, collect_filtered_todos,
    compute_todo_drawer_height,
};
use crate::tooltip::{hide_tooltip, show_tooltip_at, tooltip_for_action};
use crate::win32_ffi::*;

pub const BAR_WIDTH: i32 = 940;
pub const MINI_BAR_WIDTH: i32 = 188;
pub const COLLAPSED_HEIGHT: i32 = 34;
const MINI_X_OFFSET: i32 = BAR_WIDTH - MINI_BAR_WIDTH;
const TIMER_ID_TICK: usize = 1;
const TIMER_ID_COALESCE: usize = 2;
const TIMER_ID_TOOLTIP: usize = 3;
const TRAY_ICON_ID: UINT = 1;

thread_local! {
    static D2D_RENDERER: RefCell<Option<D2DRenderer>> = const { RefCell::new(None) };
    static REFRESH_GATE: RefCell<RefreshGate> = RefCell::new(RefreshGate::new(DEFAULT_PASSIVE_INTERVAL));
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    start_cursor_x: i32,
    start_cursor_y: i32,
    start_win_x: i32,
    start_win_y: i32,
    moved: bool,
}

fn scale_px(dip: i32, dpi: u32) -> i32 {
    let eff = if dpi >= 72 { dpi } else { 96 };
    ((dip as f32) * (eff as f32) / 96.0).round() as i32
}

fn unscale_px(px: i32, dpi: u32) -> i32 {
    let eff = if dpi >= 72 { dpi } else { 96 };
    ((px as f32) * 96.0 / (eff as f32)).round() as i32
}

fn get_window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 96;
    }
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d >= 72 { d } else { 96 }
}

struct BarUiInner {
    shared: Option<SharedHudState>,
    hit_boxes: Vec<HudHitBox>,
    hover_idx: Option<usize>,
    pressed_hit: Option<usize>,
    drag: Option<DragState>,
    drawer: TodoDrawerState,
    selected_active_chat: Option<String>,
    expanded_active_children: Vec<String>,
    ask_ui: Option<AskCardUiState>,
    minimized: bool,
    user_hidden: bool,
    tracking_mouse: bool,
    clear_done_armed_until: Option<Instant>,
    cur_width: i32,
    cur_height: i32,
    cur_x: i32,
    cur_y: i32,
    cur_dpi: u32,
    visible: bool,
}

static APP_ICON: AtomicUsize = AtomicUsize::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

static BAR_UI: Mutex<BarUiInner> = Mutex::new(BarUiInner {
    shared: None,
    hit_boxes: Vec::new(),
    hover_idx: None,
    pressed_hit: None,
    drag: None,
    drawer: TodoDrawerState {
        active: ActiveDrawer::None,
        filter: crate::todo_drawer::TodoDrawerFilter::All,
        scroll: 0,
        active_chats_scroll: 0,
        active_window_dropdown_open: false,
    },
    selected_active_chat: None,
    expanded_active_children: Vec::new(),
    ask_ui: None,
    minimized: false,
    user_hidden: false,
    tracking_mouse: false,
    clear_done_armed_until: None,
    cur_width: BAR_WIDTH,
    cur_height: COLLAPSED_HEIGHT,
    cur_x: 0,
    cur_y: 0,
    cur_dpi: 96,
    visible: true,
});

fn request_paint(hwnd: HWND, interactive: bool) {
    let delay = REFRESH_GATE.with(|cell| {
        let mut gate = cell.borrow_mut();
        gate.mark_dirty();
        gate.next_paint_delay_ms(Instant::now(), interactive)
    });
    unsafe {
        match delay {
            None => {
                let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                InvalidateRect(hwnd, null(), 0);
            }
            Some(ms) => {
                SetTimer(hwnd, TIMER_ID_COALESCE, ms, null());
            }
        }
    }
}

fn query_nearest_work_rect(x: i32, y: i32, w: i32, h: i32) -> Option<RECT> {
    let probe = RECT {
        left: x,
        top: y,
        right: x + w.max(1),
        bottom: y + h.max(1),
    };
    unsafe {
        let hmon = MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info) != 0 {
            Some(info.rcWork)
        } else {
            None
        }
    }
}

unsafe extern "system" fn enum_mon_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let out = unsafe { &mut *(data as *mut Vec<(RECT, bool)>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
        let is_primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
        out.push((info.rcWork, is_primary));
    }
    1
}

fn enumerate_monitors() -> Vec<(RECT, bool)> {
    let mut out: Vec<(RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(enum_mon_proc),
            (&mut out as *mut Vec<(RECT, bool)>) as LPARAM,
        );
    }
    out
}

fn clamp_bar_fully_visible(x: i32, y: i32, bar_px_w: i32, bar_px_h: i32, work: RECT) -> (i32, i32) {
    let max_x = (work.right - bar_px_w).max(work.left);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn compute_default_hud_pos(
    monitors: &[(RECT, bool)],
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
) -> (i32, i32) {
    let margin = scale_px(16, dpi);
    let top_off = scale_px(36, dpi);
    if let Some(&(sec_work, _)) = monitors.iter().find(|&&(_, is_pri)| !is_pri) {
        return clamp_bar_fully_visible(
            sec_work.left + margin,
            sec_work.top + top_off,
            bar_px_w,
            bar_px_h,
            sec_work,
        );
    }
    if let Some(&(pri_work, _)) = monitors.first() {
        return clamp_bar_fully_visible(
            pri_work.right - bar_px_w - margin,
            pri_work.top + top_off,
            bar_px_w,
            bar_px_h,
            pri_work,
        );
    }
    (margin, top_off)
}

fn intersection_area(a: RECT, b: RECT) -> i64 {
    let ix = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let iy = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    ix * iy
}

fn is_bar_visible_on_any_monitor(x: i32, y: i32, bar_px_w: i32, bar_px_h: i32, monitors: &[(RECT, bool)]) -> bool {
    let rect = RECT {
        left: x,
        top: y,
        right: x + bar_px_w.max(1),
        bottom: y + bar_px_h.max(1),
    };
    let bar_area = ((bar_px_w.max(1) as i64) * (bar_px_h.max(1) as i64)).max(1);
    monitors
        .iter()
        .any(|&(work, _)| intersection_area(rect, work) * 2 >= bar_area)
}

fn clamp_bar_to_work_rect(x: i32, y: i32, work: RECT) -> (i32, i32) {
    let min_x = work.left - BAR_WIDTH + 120;
    let max_x = (work.right - 120).max(min_x);
    let max_y = (work.bottom - COLLAPSED_HEIGHT).max(work.top);
    (x.clamp(min_x, max_x), y.clamp(work.top, max_y))
}

fn clamp_bar_drag_grab(x: i32, y: i32, bar_px_w: i32, bar_px_h: i32, dpi: u32, work: RECT) -> (i32, i32) {
    let grab = scale_px(120, dpi);
    let min_x = work.left - bar_px_w + grab;
    let max_x = (work.right - grab).max(min_x);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(min_x, max_x), y.clamp(work.top, max_y))
}

fn clamp_to_visible_monitor(x: i32, y: i32) -> (i32, i32) {
    match query_nearest_work_rect(x, y, BAR_WIDTH, COLLAPSED_HEIGHT) {
        Some(work) => clamp_bar_to_work_rect(x, y, work),
        None => (x, y),
    }
}

fn clamp_to_visible_monitor_dpi(x: i32, y: i32, bar_px_w: i32, bar_px_h: i32, dpi: u32) -> (i32, i32) {
    match query_nearest_work_rect(x, y, bar_px_w, bar_px_h) {
        Some(work) => clamp_bar_drag_grab(x, y, bar_px_w, bar_px_h, dpi, work),
        None => (x, y),
    }
}

fn compute_spark_popup_pos_dpi(
    bar_x: i32,
    bar_y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
    work: Option<RECT>,
) -> (i32, i32) {
    let spark_w = scale_px(560, dpi);
    let spark_h = scale_px(40, dpi);
    let gap = scale_px(6, dpi);
    let mut x = bar_x + bar_px_w - spark_w;
    let mut y = bar_y + bar_px_h + gap;
    if let Some(w) = work {
        x = x.clamp(w.left, (w.right - spark_w).max(w.left));
        if y + spark_h > w.bottom {
            y = (bar_y - spark_h - gap).max(w.top);
        }
        y = y.clamp(w.top, (w.bottom - spark_h).max(w.top));
    }
    (x, y)
}

#[cfg(test)]
fn compute_spark_popup_pos(bar_x: i32, bar_y: i32, bar_h: i32, work: Option<RECT>) -> (i32, i32) {
    compute_spark_popup_pos_dpi(bar_x, bar_y, BAR_WIDTH, bar_h, 96, work)
}

#[cfg(test)]
fn clamp_mini_to_work_rect(x: i32, y: i32, work: RECT) -> (i32, i32) {
    let max_x = (work.right - MINI_BAR_WIDTH).max(work.left);
    let max_y = (work.bottom - COLLAPSED_HEIGHT).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn clamp_mini_to_work_rect_dpi(x: i32, y: i32, mini_px_w: i32, bar_px_h: i32, work: RECT) -> (i32, i32) {
    let max_x = (work.right - mini_px_w).max(work.left);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

fn clamp_mini_to_visible_monitor_dpi(x: i32, y: i32, mini_px_w: i32, bar_px_h: i32) -> (i32, i32) {
    match query_nearest_work_rect(x, y, mini_px_w, bar_px_h) {
        Some(work) => clamp_mini_to_work_rect_dpi(x, y, mini_px_w, bar_px_h, work),
        None => (x, y),
    }
}

fn effective_bar_dip_width_for_work(work: Option<RECT>, dpi: u32) -> i32 {
    if let Some(w) = work {
        let work_dip_w = unscale_px(w.right - w.left, dpi);
        (work_dip_w - 16).clamp(580, BAR_WIDTH)
    } else {
        BAR_WIDTH
    }
}

fn compute_window_rect_for_state(
    full_x: i32,
    full_y: i32,
    pos_configured: bool,
    minimized: bool,
    dpi: u32,
) -> (i32, i32, i32) {
    let monitors = enumerate_monitors();
    let target_work = if !pos_configured || !monitors.is_empty() && !is_bar_visible_on_any_monitor(full_x, full_y, scale_px(BAR_WIDTH, dpi), scale_px(COLLAPSED_HEIGHT, dpi), &monitors) {
        monitors
            .iter()
            .find(|&&(_, is_pri)| !is_pri)
            .or_else(|| monitors.first())
            .map(|&(w, _)| w)
    } else {
        query_nearest_work_rect(full_x, full_y, scale_px(BAR_WIDTH, dpi), scale_px(COLLAPSED_HEIGHT, dpi))
    };
    let eff_dip_w = effective_bar_dip_width_for_work(target_work, dpi);
    let bar_px_w = scale_px(eff_dip_w, dpi);
    let bar_px_h = scale_px(COLLAPSED_HEIGHT, dpi);
    let mini_px_w = scale_px(MINI_BAR_WIDTH, dpi);
    let mini_px_off = scale_px((eff_dip_w - MINI_BAR_WIDTH).max(0), dpi);

    let (base_x, base_y) = if !pos_configured || (!monitors.is_empty() && !is_bar_visible_on_any_monitor(full_x, full_y, bar_px_w, bar_px_h, &monitors)) {
        compute_default_hud_pos(&monitors, bar_px_w, bar_px_h, dpi)
    } else {
        (full_x, full_y)
    };

    if !minimized {
        let (cx, cy) = if !pos_configured {
            (base_x, base_y)
        } else {
            clamp_to_visible_monitor_dpi(base_x, base_y, bar_px_w, bar_px_h, dpi)
        };
        (cx, cy, eff_dip_w)
    } else {
        let raw_mini_x = base_x + mini_px_off;
        let (mx, my) = match query_nearest_work_rect(base_x, base_y, bar_px_w, bar_px_h) {
            Some(work) => clamp_mini_to_work_rect_dpi(raw_mini_x, base_y, mini_px_w, bar_px_h, work),
            None => (raw_mini_x, base_y),
        };
        (mx, my, MINI_BAR_WIDTH)
    }
}

unsafe fn register_tray_icon(hwnd: HWND, icon: HICON) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as DWORD;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = icon;
    let tip = "AgyCockpit HUD (Left-click: Expand/Collapse • Right-click: Menu)";
    for (dst, code) in nid
        .szTip
        .iter_mut()
        .take(127)
        .zip(tip.encode_utf16())
    {
        *dst = code;
    }
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as DWORD;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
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

    unsafe {
        if let Ok(mut g) = BAR_UI.lock() {
            g.shared = Some(shared);
            g.minimized = init_min;
            g.cur_x = init_x;
            g.cur_y = init_y;
            g.cur_dpi = 96;
        }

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
            SetWindowPos(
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
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            register_tray_icon(hwnd, app_icon);
            request_paint(hwnd, true);
        }
        hwnd
    }
}

fn compute_target_window_height(
    st: &HudRuntimeState,
    minimized: bool,
    drawer: TodoDrawerState,
    expanded_active_children: &[String],
    ask_ui: &AskCardUiState,
    bar_w: i32,
) -> i32 {
    if minimized {
        return COLLAPSED_HEIGHT;
    }
    let base = match st.snapshot.asks.first() {
        Some(ask) => COLLAPSED_HEIGHT + compute_ask_card_height(ask, ask_ui, bar_w),
        None => COLLAPSED_HEIGHT,
    };
    match drawer.active {
        ActiveDrawer::Todos => base + compute_todo_drawer_height(&st.snapshot.todos, drawer.filter),
        ActiveDrawer::ActiveChats => {
            base + compute_active_chats_drawer_height(
                &st.active_chats,
                &st.unread_chats,
                &st.waiting_chats,
                expanded_active_children,
                drawer.active_window_dropdown_open,
            )
        }
        ActiveDrawer::Burn10m => {
            base + compute_burn_10m_drawer_height(st.snapshot.token_burn.as_ref())
        }
        ActiveDrawer::None => base,
    }
}

fn sync_ask_ui_for_snapshot(ui: &mut BarUiInner, st: &HudRuntimeState) -> AskCardUiState {
    let ask_ui = ui.ask_ui.get_or_insert_with(AskCardUiState::default);
    let top_id = st
        .snapshot
        .asks
        .first()
        .map(|a| a.ask_id.as_str())
        .unwrap_or("");
    if ask_ui.active_ask_id != top_id {
        ask_ui.active_ask_id = top_id.to_string();
        ask_ui.expanded = false;
        ask_ui.scroll = 0;
        ask_ui.unchecked_triage.clear();
    } else if let Some(top) = st.snapshot.asks.first() {
        let valid_ids: std::collections::HashSet<&str> =
            top.triage_items.iter().map(|i| i.id.as_str()).collect();
        ask_ui
            .unchecked_triage
            .retain(|id| valid_ids.contains(id.as_str()));
    }
    ask_ui.clone()
}

fn sync_feedback_timer(hwnd: HWND, shared: &SharedHudState) {
    let needs_tick = shared
        .lock()
        .ok()
        .is_some_and(|st| st.feedback_until_tick > 0);
    unsafe {
        if needs_tick {
            SetTimer(hwnd, TIMER_ID_TICK, 1000, null());
        } else {
            let _ = KillTimer(hwnd, TIMER_ID_TICK);
        }
    }
}

fn sync_geometry_and_visibility(hwnd: HWND, interactive: bool) {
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
        && let Some(work) = query_nearest_work_rect(next_x, next_y, target_px_w, scale_px(COLLAPSED_HEIGHT, dpi))
        && next_y + target_px_h > work.bottom
    {
        next_y = (work.bottom - target_px_h).max(work.top);
        let (cx, _) = clamp_bar_drag_grab(next_x, next_y, target_px_w, target_px_h, dpi, work);
        next_x = cx;
    }

    let show_cmd = if should_show != ui.visible {
        ui.visible = should_show;
        Some(if should_show { SW_SHOWNOACTIVATE } else { SW_HIDE })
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

    unsafe {
        if let Some(cmd) = show_cmd {
            ShowWindow(hwnd, cmd);
        }
        if let Some((x, y, pw, ph, ppad)) = pos_update {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x - ppad,
                y - ppad,
                pw + ppad * 2,
                ph + ppad * 2,
                SWP_NOACTIVATE,
            );
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
        }
    }
    if pos_update.is_none() {
        request_paint(hwnd, interactive);
    }
}

unsafe fn paint_hud(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
    let _hdc = unsafe { BeginPaint(hwnd, &mut ps) };

    let mut client = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut client);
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

    let (state_snap, hover_idx, minimized, drawer, selected_active_chat, expanded_active_children, ask_ui) = {
        let Ok(ui) = BAR_UI.lock() else {
            unsafe {
                EndPaint(hwnd, &ps);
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

    unsafe {
        EndPaint(hwnd, &ps);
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

fn scroll_hud_by(hwnd: HWND, delta_rows: i32) {
    let mut changed = false;
    if let Ok(mut ui) = BAR_UI.lock() {
        let ask_expanded = ui.ask_ui.as_ref().is_some_and(|a| a.expanded);
        if ask_expanded && !ui.drawer.is_open() {
            let total = ui
                .shared
                .as_ref()
                .and_then(|s| s.lock().ok())
                .and_then(|st| st.snapshot.asks.first().map(|a| a.triage_items.len()))
                .unwrap_or(0);
            let max_scroll = total.saturating_sub(MAX_VISIBLE_TRIAGE_ROWS);
            if let Some(ask_ui) = ui.ask_ui.as_mut() {
                let cur = ask_ui.scroll.min(max_scroll) as i32;
                let next = (cur + delta_rows).clamp(0, max_scroll as i32) as usize;
                if next != ask_ui.scroll {
                    ask_ui.scroll = next;
                    changed = true;
                }
            }
        } else if ui.drawer.active == ActiveDrawer::Todos {
            let total = ui
                .shared
                .as_ref()
                .and_then(|s| s.lock().ok())
                .map(|st| collect_filtered_todos(&st.snapshot.todos, ui.drawer.filter).len())
                .unwrap_or(0);
            let max_scroll = total.saturating_sub(MAX_VISIBLE_TODO_ROWS);
            let cur = ui.drawer.scroll.min(max_scroll) as i32;
            let next = (cur + delta_rows).clamp(0, max_scroll as i32) as usize;
            if next != ui.drawer.scroll {
                ui.drawer.scroll = next;
                changed = true;
            }
        } else if ui.drawer.active == ActiveDrawer::ActiveChats {
            if ui.drawer.active_window_dropdown_open {
                ui.drawer.active_window_dropdown_open = false;
                changed = true;
            }
            let total = ui
                .shared
                .as_ref()
                .and_then(|s| s.lock().ok())
                .map(|st| {
                    count_display_chat_rows(
                        &st.active_chats,
                        &st.unread_chats,
                        &st.waiting_chats,
                        &ui.expanded_active_children,
                    )
                })
                .unwrap_or(0);
            let max_scroll = total.saturating_sub(MAX_VISIBLE_ACTIVE_CHAT_ROWS);
            let cur = ui.drawer.active_chats_scroll.min(max_scroll) as i32;
            let next = (cur + delta_rows).clamp(0, max_scroll as i32) as usize;
            if next != ui.drawer.active_chats_scroll {
                ui.drawer.active_chats_scroll = next;
                changed = true;
            }
        }
    }
    if changed {
        request_paint(hwnd, true);
    }
}

fn dispatch_click(hwnd: HWND, x: i32, y: i32) {
    let (found_hit, shared_opt, bar_x, bar_y, bar_h, dpi) = {
        let Ok(ui) = BAR_UI.lock() else {
            return;
        };
        let hb = ui
            .hit_boxes
            .iter()
            .find(|hb| hb.rect.contains(x, y))
            .cloned();
        (hb, ui.shared.clone(), ui.cur_x, ui.cur_y, ui.cur_height, ui.cur_dpi)
    };
    let (Some(hit), Some(shared)) = (found_hit, shared_opt) else {
        return;
    };
    let hit_rect = hit.rect;
    let act = hit.action;
    let hwnd_bits = hwnd as usize;
    match act {
        HudAction::ToggleAskExpand => {
            if let Ok(mut ui) = BAR_UI.lock() {
                let ask_ui = ui.ask_ui.get_or_insert_with(AskCardUiState::default);
                ask_ui.expanded = !ask_ui.expanded;
                ask_ui.scroll = 0;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::ToggleTriageItem(conv_id) => {
            if let Ok(mut ui) = BAR_UI.lock() {
                let ask_ui = ui.ask_ui.get_or_insert_with(AskCardUiState::default);
                if !ask_ui.unchecked_triage.remove(&conv_id) {
                    ask_ui.unchecked_triage.insert(conv_id);
                }
            }
            request_paint(hwnd, true);
        }
        HudAction::CloseSelectedTriage(conv_ids) => {
            if let Ok(mut ui) = BAR_UI.lock()
                && let Some(ask_ui) = ui.ask_ui.as_mut()
            {
                ask_ui.expanded = false;
                ask_ui.unchecked_triage.clear();
            }
            fire_close_triage_selected(shared, hwnd_bits, conv_ids);
        }
        HudAction::ResolveAsk(ask_id, choice, is_hygiene) => {
            if let Ok(mut ui) = BAR_UI.lock()
                && let Some(ask_ui) = ui.ask_ui.as_mut()
            {
                ask_ui.expanded = false;
                ask_ui.unchecked_triage.clear();
            }
            fire_ask_resolution(shared, hwnd_bits, ask_id, choice, is_hygiene);
        }
        HudAction::ToggleActiveChatsDrawer => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active.toggle(ActiveDrawer::ActiveChats);
                ui.drawer.active_window_dropdown_open = false;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::OpenWaitingChats | HudAction::OpenUnreadChats => {
            if let Ok(mut ui) = BAR_UI.lock() {
                if ui.drawer.active == ActiveDrawer::ActiveChats && ui.drawer.active_chats_scroll == 0 {
                    ui.drawer.active = ActiveDrawer::None;
                } else {
                    ui.drawer.active = ActiveDrawer::ActiveChats;
                    ui.drawer.active_chats_scroll = 0;
                }
                ui.drawer.active_window_dropdown_open = false;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::ToggleBurn10mDrawer => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active.toggle(ActiveDrawer::Burn10m);
                ui.drawer.active_window_dropdown_open = false;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::SelectActiveChat(cid) => {
            if let Ok(mut ui) = BAR_UI.lock() {
                if ui.selected_active_chat.as_deref() == Some(cid.as_str()) {
                    ui.selected_active_chat = None;
                } else {
                    ui.selected_active_chat = Some(cid);
                }
            }
            request_paint(hwnd, true);
        }
        HudAction::ToggleActiveChatChildren(cid) => {
            if let Ok(mut ui) = BAR_UI.lock() {
                if let Some(pos) = ui.expanded_active_children.iter().position(|x| x == &cid) {
                    ui.expanded_active_children.remove(pos);
                } else {
                    ui.expanded_active_children.push(cid);
                }
                let total = ui
                    .shared
                    .as_ref()
                    .and_then(|s| s.lock().ok())
                    .map(|st| {
                        count_display_chat_rows(
                            &st.active_chats,
                            &st.unread_chats,
                            &st.waiting_chats,
                            &ui.expanded_active_children,
                        )
                    })
                    .unwrap_or(0);
                let max_scroll = total.saturating_sub(MAX_VISIBLE_ACTIVE_CHAT_ROWS);
                ui.drawer.active_chats_scroll = ui.drawer.active_chats_scroll.min(max_scroll);
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::ScrollActiveChats(delta) => {
            scroll_hud_by(hwnd, delta);
        }
        HudAction::ToggleActiveWindowDropdown => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active_window_dropdown_open = !ui.drawer.active_window_dropdown_open;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::SetActiveChatsWindow(mins) => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active_window_dropdown_open = false;
                ui.drawer.active_chats_scroll = 0;
                ui.hover_idx = None;
            }
            fire_set_active_chats_window(shared, hwnd_bits, mins);
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::CloseDrawer => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active.close();
                ui.drawer.active_window_dropdown_open = false;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::ToggleTodoDrawer => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.active.toggle(ActiveDrawer::Todos);
                ui.drawer.active_window_dropdown_open = false;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::SetTodoFilter(flt) => {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.drawer.filter = flt;
                ui.drawer.scroll = 0;
                ui.hover_idx = None;
            }
            sync_geometry_and_visibility(hwnd, true);
        }
        HudAction::ScrollTodos(delta) => {
            scroll_hud_by(hwnd, delta);
        }
        HudAction::ToggleTodoItem(item_id) => {
            fire_todo_op(
                shared,
                hwnd_bits,
                json!({ "op": "toggle_done", "item_id": item_id }),
                "",
            );
        }
        HudAction::CopyTodoText(text) => {
            let copied = copy_text_to_clipboard(hwnd, &text);
            let preview: String = text.chars().take(48).collect();
            let msg = if copied {
                if text.chars().count() > 48 {
                    format!("📋 Copied: {preview}…")
                } else {
                    format!("📋 Copied: {preview}")
                }
            } else {
                "⚠ Clipboard busy — click again".to_string()
            };
            if let Ok(mut st) = shared.lock() {
                st.last_feedback = msg;
                st.feedback_until_tick = 3;
            }
            sync_feedback_timer(hwnd, &shared);
            request_paint(hwnd, true);
        }
        HudAction::PromoteTodoItem(item_id) => {
            fire_todo_op(
                shared,
                hwnd_bits,
                json!({ "op": "promote_top", "item_id": item_id }),
                "🔥 Updated Top 3 Focus",
            );
        }
        HudAction::DropTodoItem(item_id) => {
            fire_todo_op(
                shared,
                hwnd_bits,
                json!({ "op": "drop", "item_id": item_id }),
                "✓ Dropped item",
            );
        }
        HudAction::ClearDoneTodos => {
            let confirmed = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    let now = Instant::now();
                    if ui.clear_done_armed_until.is_some_and(|dl| now <= dl) {
                        ui.clear_done_armed_until = None;
                        true
                    } else {
                        ui.clear_done_armed_until = Some(now + std::time::Duration::from_secs(4));
                        false
                    }
                })
                .unwrap_or(false);
            if confirmed {
                fire_todo_op(
                    shared,
                    hwnd_bits,
                    json!({ "op": "clear_done" }),
                    "✓ Cleared completed items",
                );
            } else {
                if let Ok(mut st) = shared.lock() {
                    st.last_feedback = "Click Clear Done again to confirm".to_string();
                    st.feedback_until_tick = 4;
                }
                sync_feedback_timer(hwnd, &shared);
                request_paint(hwnd, true);
            }
        }
        HudAction::LockFocusTodo(text, project) => {
            fire_focus_op(
                shared,
                hwnd_bits,
                json!({ "op": "set_focus", "text": text, "project": project }),
                "🎯 Locked North-Star Focus",
            );
        }
        HudAction::ClearFocus => {
            if let Ok(mut st) = shared.lock() {
                st.snapshot.focus.focus_text.clear();
                st.snapshot.focus.focus_project.clear();
                st.snapshot.focus.focus_started_ms = 0;
                st.snapshot.focus.focus_elapsed_mins = 0;
            }
            fire_focus_op(
                shared,
                hwnd_bits,
                json!({ "op": "clear_focus" }),
                "✓ Cleared pinned focus",
            );
            request_paint(hwnd, true);
        }
        HudAction::OpenHudMenu => {
            hide_tooltip();
            unsafe { let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP); }
            let pad = scale_px(SHADOW_PAD, dpi);
            let ax = (bar_x - pad) + scale_px(hit_rect.right, dpi);
            let ay = (bar_y - pad) + scale_px(hit_rect.bottom + 4, dpi);
            show_hud_context_menu(hwnd, false, Some((ax, ay)));
        }
        HudAction::OpenSpark => {
            let dpi = get_window_dpi(hwnd);
            let bar_px_w = scale_px(BAR_WIDTH, dpi);
            let bar_px_h = scale_px(bar_h, dpi);
            let work = query_nearest_work_rect(bar_x, bar_y, bar_px_w, bar_px_h);
            let (sx, sy) = compute_spark_popup_pos_dpi(bar_x, bar_y, bar_px_w, bar_px_h, dpi, work);
            open_spark_at(sx, sy, dpi);
        }
        HudAction::ToggleMiniBar => {
            let next_min = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    ui.minimized = !ui.minimized;
                    if ui.minimized {
                        ui.drawer.active.close();
                        ui.drawer.active_window_dropdown_open = false;
                        if let Some(ask_ui) = ui.ask_ui.as_mut() {
                            ask_ui.expanded = false;
                        }
                    }
                    ui.hover_idx = None;
                    ui.minimized
                })
                .unwrap_or(false);
            hide_tooltip();
            stage_and_fire_hud_minimized(shared, hwnd_bits, next_min);
            sync_geometry_and_visibility(hwnd, true);
        }
    }
}

fn finish_drag_if_any(hwnd: HWND) {
    let (drag_opt, cur_x, cur_y, is_minimized, dpi, shared_opt) = {
        let Ok(mut ui) = BAR_UI.lock() else {
            return;
        };
        let drag = ui.drag.take();
        (drag, ui.cur_x, ui.cur_y, ui.minimized, ui.cur_dpi, ui.shared.clone())
    };
    let Some(drag) = drag_opt else {
        return;
    };
    if !drag.moved {
        if is_minimized {
            if let Ok(mut ui) = BAR_UI.lock() {
                ui.minimized = false;
                ui.hover_idx = None;
            }
            if let Some(shared) = shared_opt {
                stage_and_fire_hud_minimized(shared, hwnd as usize, false);
            }
            sync_geometry_and_visibility(hwnd, true);
        } else {
            // Stationary click on empty HUD bar space closes open dropdown/drawer cleanly.
            let mut changed = false;
            if let Ok(mut ui) = BAR_UI.lock() {
                if ui.drawer.active_window_dropdown_open {
                    ui.drawer.active_window_dropdown_open = false;
                    changed = true;
                } else if ui.drawer.is_open() {
                    ui.drawer.active.close();
                    changed = true;
                }
            }
            if changed {
                sync_geometry_and_visibility(hwnd, true);
            }
        }
        return;
    }
    let bar_px_h = scale_px(COLLAPSED_HEIGHT, dpi);
    let (final_x, final_y) = if is_minimized {
        clamp_mini_to_visible_monitor_dpi(cur_x, cur_y, scale_px(MINI_BAR_WIDTH, dpi), bar_px_h)
    } else {
        clamp_to_visible_monitor_dpi(cur_x, cur_y, scale_px(BAR_WIDTH, dpi), bar_px_h, dpi)
    };
    let pad_px = scale_px(SHADOW_PAD, dpi);
    if final_x != cur_x || final_y != cur_y {
        if let Ok(mut ui) = BAR_UI.lock() {
            ui.cur_x = final_x;
            ui.cur_y = final_y;
        }
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                final_x - pad_px,
                final_y - pad_px,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    if let Some(shared) = shared_opt {
        let stored_x = if is_minimized {
            final_x - scale_px(MINI_X_OFFSET, dpi)
        } else {
            final_x
        };
        let seq = stage_local_hud_pos(&shared, stored_x, final_y);
        fire_hud_position(shared, hwnd as usize, seq, stored_x, final_y);
    }
}

fn open_browser_view(hwnd: HWND, shared_opt: Option<SharedHudState>, view: &'static str) {
    let hwnd_bits = hwnd as usize;
    std::thread::spawn(move || {
        match crate::sse_client::request_ui_launch_url(view) {
            Ok(url) => {
                let op = to_wide("open");
                let target = to_wide(&url);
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
                    g.last_feedback = format!(
                        "⚠ AgyCockpit :{} offline",
                        crate::sse_client::current_server_port()
                    );
                    g.feedback_until_tick = 3;
                }
                unsafe {
                    let _ = PostMessageW(hwnd_bits as HWND, WM_APP_REFRESH, 0, 0);
                }
            }
        }
    });
}

fn show_hud_context_menu(hwnd: HWND, from_tray: bool, anchor: Option<(i32, i32)>) {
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
    let (is_mini, is_hidden, todos_path, focus_text, auto_archive, close_triage, shared_opt, dpi) =
        BAR_UI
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
            .unwrap_or((false, false, String::new(), String::new(), false, false, None, 96));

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
            AppendMenuW(menu, MF_STRING, CMD_CLEAR_FOCUS, to_wide("Clear Pinned Focus").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        }
        let aa_flags = if auto_archive { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(
            menu,
            aa_flags,
            CMD_TOGGLE_AUTO_ARCHIVE,
            to_wide("Auto-Archive ✓[DONE] Chats (>5h)").as_ptr(),
        );
        let ct_flags = if close_triage { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(
            menu,
            ct_flags,
            CMD_TOGGLE_CLOSE_TRIAGE,
            to_wide("4h Idle Close-Triage Prompt").as_ptr(),
        );
        if !todos_path.trim().is_empty() {
            AppendMenuW(menu, MF_STRING, CMD_OPEN_TODOS, to_wide("Open TODOS.md").as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let compact_flags = if is_mini { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(menu, compact_flags, CMD_COMPACT, to_wide("Compact Pill Mode").as_ptr());
        if from_tray {
            AppendMenuW(menu, MF_STRING, CMD_BRING_HERE, to_wide("Bring HUD Here").as_ptr());
        }
        for (i, &(_work, is_pri)) in monitors.iter().take(6).enumerate() {
            let label = if is_pri {
                format!("Move to Monitor {} (Primary)", i + 1)
            } else {
                format!("Move to Monitor {}", i + 1)
            };
            AppendMenuW(menu, MF_STRING, CMD_MOVE_MON_BASE + i, to_wide(&label).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let hide_lbl = if is_hidden { "Show HUD Bar" } else { "Hide Bar (Keep Tray Icon)" };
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
        SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | align_flags,
            px,
            py,
            0,
            hwnd,
            null(),
        ) as usize;
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        picked
    };

    let bar_px_w = scale_px(BAR_WIDTH, dpi);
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
            unsafe { GetCursorPos(&mut pt); }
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
            let raw_x = if is_pri { work.right - bar_px_w - margin } else { work.left + margin };
            let (nx, ny) = clamp_bar_fully_visible(raw_x, work.top + top_off, bar_px_w, bar_px_h, work);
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
            unsafe {
                let _ = ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), SW_SHOW);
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
            // Persist `hud_enabled = false` synchronously before destroying the window so
            // the server's 30s watchdog does not resurrect the HUD after an explicit Quit.
            let _ = crate::sse_client::http_request(
                "POST",
                "/api/cockpit/focus",
                Some(&json!({ "op": "set_hud", "hud_enabled": false })),
            );
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn hud_bar_wndproc(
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
                unsafe {
                    SetCursor(LoadCursorW(
                        null_mut(),
                        if over_btn { IDC_HAND } else { IDC_SIZEALL },
                    ));
                }
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                paint_hud(hwnd);
            }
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
            if new_dpi >= 72 && let Ok(mut ui) = BAR_UI.lock() {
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
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                    InvalidateRect(hwnd, null(), 0);
                }
                return 0;
            }
            if wparam == TIMER_ID_TOOLTIP {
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
            0
        }
        WM_RBUTTONUP => {
            hide_tooltip();
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let had_drag = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    let dragging = ui.drag.take().is_some();
                    ui.pressed_hit = None;
                    dragging
                })
                .unwrap_or(false);
            if had_drag {
                unsafe {
                    ReleaseCapture();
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
            unsafe { let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP); }
            let mut need_capture = false;
            let mut repaint = false;
            let mut over_btn = false;
            if let Ok(mut ui) = BAR_UI.lock() {
                if let Some(idx) = ui.hit_boxes.iter().position(|hb| hb.rect.contains(x, y)) {
                    ui.pressed_hit = Some(idx);
                    ui.drag = None;
                    over_btn = true;
                    need_capture = true;
                } else {
                    ui.pressed_hit = None;
                    let mut pt = POINT::default();
                    unsafe {
                        GetCursorPos(&mut pt);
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
            unsafe { let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP); }
            let active_drag = BAR_UI.lock().ok().and_then(|ui| ui.drag);
            if let Some(mut drag) = active_drag {
                let mut pt = POINT::default();
                unsafe {
                    GetCursorPos(&mut pt);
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
                let (shared_opt, is_minimized) = if let Ok(mut ui) = BAR_UI.lock() {
                    ui.drag = Some(drag);
                    if let Some((nx, ny)) = move_target {
                        ui.cur_x = nx;
                        ui.cur_y = ny;
                    }
                    (ui.shared.clone(), ui.minimized)
                } else {
                    (None, false)
                };
                if let Some((nx, ny)) = move_target {
                    if let Some(shared) = shared_opt {
                        let stored_x = if is_minimized {
                            nx - scale_px(MINI_X_OFFSET, dpi)
                        } else {
                            nx
                        };
                        let _ = stage_local_hud_pos(&shared, stored_x, ny);
                    }
                    let pad_px = scale_px(SHADOW_PAD, dpi);
                    unsafe {
                        SetWindowPos(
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
                    TrackMouseEvent(&mut tme);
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
            unsafe { let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP); }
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
            unsafe { let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP); }
            let is_dragging = BAR_UI.lock().map(|ui| ui.drag.is_some()).unwrap_or(false);
            unsafe {
                ReleaseCapture();
            }
            if is_dragging {
                finish_drag_if_any(hwnd);
                return 0;
            }
            let should_dispatch = BAR_UI
                .lock()
                .ok()
                .map(|mut ui| {
                    let pressed = ui.pressed_hit.take();
                    let released = ui.hit_boxes.iter().position(|hb| hb.rect.contains(x, y));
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
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TICK);
                let _ = KillTimer(hwnd, TIMER_ID_COALESCE);
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
                hide_tooltip();
                remove_tray_icon(hwnd);
                PostQuitMessage(0);
            }
            0
        }
        _ => {
            let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
            if taskbar_msg != 0 && msg == taskbar_msg {
                let icon = APP_ICON.load(Ordering::Acquire) as HICON;
                if !icon.is_null() {
                    unsafe {
                        register_tray_icon(hwnd, icon);
                    }
                    return 0;
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_allows_zero_origin_and_negative_monitor_coords() {
        let primary = RECT { left: 0, top: 0, right: 2560, bottom: 1400 };
        assert_eq!(clamp_bar_to_work_rect(0, 0, primary), (0, 0));

        let left_mon = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        assert_eq!(clamp_bar_to_work_rect(-400, 32, left_mon), (-400, 32));
        assert_eq!(clamp_bar_to_work_rect(-120, 10, left_mon), (-120, 10));
        assert_eq!(
            clamp_bar_to_work_rect(-9999, -50, primary),
            (120 - BAR_WIDTH, 0)
        );
        assert_eq!(
            clamp_bar_to_work_rect(9999, 9999, primary),
            (2560 - 120, 1400 - COLLAPSED_HEIGHT)
        );
    }

    #[test]
    fn spark_popup_opens_below_normally_and_flips_above_near_bottom() {
        let mon = RECT { left: 2560, top: 0, right: 5120, bottom: 1400 };
        assert_eq!(
            compute_spark_popup_pos(2576, 48, COLLAPSED_HEIGHT, Some(mon)),
            (2576 + BAR_WIDTH - 560, 48 + COLLAPSED_HEIGHT + 6)
        );
        assert_eq!(
            compute_spark_popup_pos(2576, 1360, COLLAPSED_HEIGHT, Some(mon)),
            (2576 + BAR_WIDTH - 560, 1360 - 40 - 6)
        );
        assert_eq!(
            compute_spark_popup_pos(4900, 48, COLLAPSED_HEIGHT, Some(mon)),
            (5120 - 560, 48 + COLLAPSED_HEIGHT + 6)
        );
    }

    #[test]
    fn mini_pill_keeps_expand_button_fully_inside_monitor_bounds() {
        let mon = RECT { left: 2560, top: 0, right: 5120, bottom: 1400 };
        let (mx, my) = clamp_mini_to_work_rect(2576 + MINI_X_OFFSET, 48, mon);
        assert_eq!((mx, my), (2576 + MINI_X_OFFSET, 48));
        let (rx, ry) = clamp_mini_to_work_rect(6000, -20, mon);
        assert_eq!((rx, ry), (5120 - MINI_BAR_WIDTH, 0));
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn notifyicondataw_matches_win64_abi_size() {
        assert_eq!(std::mem::size_of::<NOTIFYICONDATAW>(), 976);
    }

    #[test]
    fn default_placement_handles_single_monitor_and_multi_monitor_without_clipping() {
        let one_mon = vec![(RECT { left: 0, top: 0, right: 1920, bottom: 1040 }, true)];
        let (x1, y1) = compute_default_hud_pos(&one_mon, BAR_WIDTH, COLLAPSED_HEIGHT, 96);
        assert!(x1 >= 0 && x1 + BAR_WIDTH <= 1920, "x1={x1} clipped on 1-monitor laptop");
        assert!(y1 >= 0 && y1 + COLLAPSED_HEIGHT <= 1040);

        let dual_right = vec![
            (RECT { left: 0, top: 0, right: 2560, bottom: 1400 }, true),
            (RECT { left: 2560, top: 0, right: 5120, bottom: 1400 }, false),
        ];
        let (x2, y2) = compute_default_hud_pos(&dual_right, BAR_WIDTH, COLLAPSED_HEIGHT, 96);
        assert_eq!((x2, y2), (2576, 36));

        let dual_left = vec![
            (RECT { left: 0, top: 0, right: 1920, bottom: 1040 }, true),
            (RECT { left: -1920, top: 0, right: 0, bottom: 1040 }, false),
        ];
        let (x3, y3) = compute_default_hud_pos(&dual_left, BAR_WIDTH, COLLAPSED_HEIGHT, 96);
        assert_eq!((x3, y3), (-1904, 36));

        // 150% DPI scaling round-trip
        assert_eq!(scale_px(940, 144), 1410);
        assert_eq!(unscale_px(1410, 144), 940);
    }
}
