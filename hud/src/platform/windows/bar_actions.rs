//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/bar_actions.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Win32 HUD interactive state (`BAR_UI` mutex, `DragState`), Win32 monitor enumeration & DPI queries, mouse-wheel row scrolling, drag-finish clamping, and `HudAction` click dispatcher.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{collections::HashSet, ptr, sync, time}, serde_json, crate::{active_chats_data, ask_card_paint, burn_10m_drawer, hud_actions, layout, sse_client, state_types, todo_drawer}, crate::platform::windows::*
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Drop `BAR_UI` mutex lock before calling `SetWindowPos`, `ShowWindow`, or modal popup menus so re-entrant Win32 window messages never deadlock.
//!    - Never:     Never hold `BAR_UI` across blocking I/O or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `BAR_UI`, `BarUiInner`, `DragState`, Win32 timer IDs, `enumerate_monitors`, `dispatch_click`, and `finish_drag_if_any`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::collections::HashSet;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::active_chats_data::{
    MAX_VISIBLE_ACTIVE_CHAT_ROWS, compute_active_chats_drawer_height, count_display_chat_rows,
};
use crate::ask_card_paint::{AskCardUiState, MAX_VISIBLE_TRIAGE_ROWS, compute_ask_card_height};
use crate::burn_10m_drawer::compute_burn_10m_drawer_height;
use crate::hud_actions::{HudAction, HudHitBox, TodoDrawerFilter, TodoDrawerState};
use crate::layout::{
    ActiveDrawer, BAR_WIDTH, COLLAPSED_HEIGHT, MINI_BAR_WIDTH, SHADOW_PAD,
    clamp_bar_drag_grab, clamp_bar_to_work_rect, clamp_mini_to_work_rect_dpi,
    compute_default_hud_pos, compute_spark_popup_pos_dpi, effective_bar_dip_width_for_work,
    is_bar_visible_on_any_monitor, scale_px,
};
use crate::sse_client::{
    fire_ask_resolution, fire_close_triage_selected, fire_focus_op, fire_hud_position,
    fire_set_active_chats_window, fire_todo_op, stage_and_fire_hud_minimized, stage_local_hud_pos,
};
use crate::state_types::{HudRuntimeState, SharedHudState};
use crate::todo_drawer::{
    MAX_VISIBLE_TODO_ROWS, collect_filtered_todos, compute_todo_drawer_height,
};

use super::bar_menu::show_hud_context_menu;
use super::bar_window::{request_paint, sync_geometry_and_visibility};
use super::spark_popup::open_spark_at;
use super::tooltip::hide_tooltip;
use super::win32_ffi::{
    BOOL, DWORD, EnumDisplayMonitors, GetDpiForWindow, GetMonitorInfoW, HDC, HMONITOR, HWND,
    HWND_TOPMOST, KillTimer, LPARAM, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOF_PRIMARY,
    MonitorFromRect, RECT, SWP_NOACTIVATE, SWP_NOSIZE, SetTimer, SetWindowPos,
    copy_text_to_clipboard,
};

pub const TIMER_ID_TICK: usize = 1;
pub const TIMER_ID_COALESCE: usize = 2;
pub const TIMER_ID_TOOLTIP: usize = 3;

#[derive(Debug, Clone, Copy)]
pub struct DragState {
    pub start_cursor_x: i32,
    pub start_cursor_y: i32,
    pub start_win_x: i32,
    pub start_win_y: i32,
    pub moved: bool,
}

pub struct BarUiInner {
    pub shared: Option<SharedHudState>,
    pub hit_boxes: Vec<HudHitBox>,
    pub hover_idx: Option<usize>,
    pub pressed_action: Option<HudAction>,
    pub drag: Option<DragState>,
    pub drawer: TodoDrawerState,
    pub selected_active_chat: Option<String>,
    pub expanded_active_children: Vec<String>,
    pub ask_ui: Option<AskCardUiState>,
    pub minimized: bool,
    pub user_hidden: bool,
    pub tracking_mouse: bool,
    pub clear_done_armed_until: Option<Instant>,
    pub cur_width: i32,
    pub cur_height: i32,
    pub cur_x: i32,
    pub cur_y: i32,
    pub cur_dpi: u32,
    pub visible: bool,
}

pub static BAR_UI: Mutex<BarUiInner> = Mutex::new(BarUiInner {
    shared: None,
    hit_boxes: Vec::new(),
    hover_idx: None,
    pressed_action: None,
    drag: None,
    drawer: TodoDrawerState {
        active: ActiveDrawer::None,
        filter: TodoDrawerFilter::All,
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

pub fn get_window_dpi(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 96;
    }
    // SAFETY: `GetDpiForWindow` safely queries Per-Monitor-V2 DPI for a non-null `HWND`.
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d >= 72 { d } else { 96 }
}

pub fn query_nearest_work_rect(x: i32, y: i32, w: i32, h: i32) -> Option<RECT> {
    let probe = RECT {
        left: x,
        top: y,
        right: x + w.max(1),
        bottom: y + h.max(1),
    };
    // SAFETY: `MonitorFromRect` + `GetMonitorInfoW` read display work bounds into a sized stack `MONITORINFO`.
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
    // SAFETY: `data` points exclusively to the caller's stack `Vec<(RECT, bool)>` for the synchronous `EnumDisplayMonitors` call.
    let out = unsafe { &mut *(data as *mut Vec<(RECT, bool)>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
        ..Default::default()
    };
    // SAFETY: Queries monitor info for `hmon` supplied by User32 enumeration callback.
    if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
        let is_primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
        out.push((info.rcWork, is_primary));
    }
    1
}

pub fn enumerate_monitors() -> Vec<(RECT, bool)> {
    let mut out: Vec<(RECT, bool)> = Vec::new();
    // SAFETY: Synchronous callback enumeration passing `&raw mut out` which stays valid until `EnumDisplayMonitors` returns.
    unsafe {
        let _ = EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(enum_mon_proc),
            (&raw mut out) as LPARAM,
        );
    }
    out
}

pub fn clamp_to_visible_monitor(x: i32, y: i32) -> (i32, i32) {
    match query_nearest_work_rect(x, y, BAR_WIDTH, COLLAPSED_HEIGHT) {
        Some(work) => clamp_bar_to_work_rect(x, y, work),
        None => (x, y),
    }
}

pub fn clamp_to_visible_monitor_dpi(
    x: i32,
    y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
) -> (i32, i32) {
    match query_nearest_work_rect(x, y, bar_px_w, bar_px_h) {
        Some(work) => clamp_bar_drag_grab(x, y, bar_px_w, bar_px_h, dpi, work),
        None => (x, y),
    }
}

fn clamp_mini_to_visible_monitor_dpi(
    x: i32,
    y: i32,
    mini_px_w: i32,
    bar_px_h: i32,
) -> (i32, i32) {
    match query_nearest_work_rect(x, y, mini_px_w, bar_px_h) {
        Some(work) => clamp_mini_to_work_rect_dpi(x, y, mini_px_w, bar_px_h, work),
        None => (x, y),
    }
}

pub fn compute_window_rect_for_state(
    full_x: i32,
    full_y: i32,
    pos_configured: bool,
    minimized: bool,
    dpi: u32,
) -> (i32, i32, i32) {
    let monitors = enumerate_monitors();
    let target_work = if !pos_configured
        || (!monitors.is_empty()
            && !is_bar_visible_on_any_monitor(
                full_x,
                full_y,
                scale_px(BAR_WIDTH, dpi),
                scale_px(COLLAPSED_HEIGHT, dpi),
                &monitors,
            ))
    {
        monitors
            .iter()
            .find(|&&(_, is_pri)| !is_pri)
            .or_else(|| monitors.first())
            .map(|&(w, _)| w)
    } else {
        query_nearest_work_rect(
            full_x,
            full_y,
            scale_px(BAR_WIDTH, dpi),
            scale_px(COLLAPSED_HEIGHT, dpi),
        )
    };
    let eff_dip_w = effective_bar_dip_width_for_work(target_work, dpi);
    let bar_px_w = scale_px(eff_dip_w, dpi);
    let bar_px_h = scale_px(COLLAPSED_HEIGHT, dpi);
    let mini_px_w = scale_px(MINI_BAR_WIDTH, dpi);
    let mini_px_off = scale_px((eff_dip_w - MINI_BAR_WIDTH).max(0), dpi);

    let (base_x, base_y) = if !pos_configured
        || (!monitors.is_empty()
            && !is_bar_visible_on_any_monitor(full_x, full_y, bar_px_w, bar_px_h, &monitors))
    {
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

pub fn compute_target_window_height(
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

pub fn sync_ask_ui_for_snapshot(ui: &mut BarUiInner, st: &HudRuntimeState) -> AskCardUiState {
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
        let valid_ids: HashSet<&str> = top.triage_items.iter().map(|i| i.id.as_str()).collect();
        ask_ui
            .unchecked_triage
            .retain(|id| valid_ids.contains(id.as_str()));
    }
    ask_ui.clone()
}

pub fn sync_feedback_timer(hwnd: HWND, shared: &SharedHudState) {
    let needs_tick = shared
        .lock()
        .ok()
        .is_some_and(|st| st.feedback_until_tick > 0);
    // SAFETY: Arms or cancels the 1-second feedback expiry timer (`0 Hz` when idle) on the live HUD `hwnd`.
    unsafe {
        if needs_tick {
            SetTimer(hwnd, TIMER_ID_TICK, 1000, null());
        } else {
            let _ = KillTimer(hwnd, TIMER_ID_TICK);
        }
    }
}

pub fn scroll_hud_by(hwnd: HWND, delta_rows: i32) {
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

pub fn dispatch_click(hwnd: HWND, x: i32, y: i32) {
    let (found_hit, shared_opt, bar_x, bar_y, bar_h, dpi) = {
        let Ok(ui) = BAR_UI.lock() else {
            return;
        };
        let hb = ui
            .hit_boxes
            .iter()
            .find(|hb| hb.rect.contains(x, y))
            .cloned();
        (
            hb,
            ui.shared.clone(),
            ui.cur_x,
            ui.cur_y,
            ui.cur_height,
            ui.cur_dpi,
        )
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
                if ui.drawer.active == ActiveDrawer::ActiveChats
                    && ui.drawer.active_chats_scroll == 0
                {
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
        HudAction::ScrollActiveChats(delta) | HudAction::ScrollTodos(delta) => {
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
                        ui.clear_done_armed_until = Some(now + Duration::from_secs(4));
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
            // SAFETY: Cancels pending tooltip timer on live `hwnd` before opening popup menu.
            unsafe {
                let _ = KillTimer(hwnd, TIMER_ID_TOOLTIP);
            }
            let pad = scale_px(SHADOW_PAD, dpi);
            let ax = (bar_x - pad) + scale_px(hit_rect.right, dpi);
            let ay = (bar_y - pad) + scale_px(hit_rect.bottom + 4, dpi);
            show_hud_context_menu(hwnd, false, Some((ax, ay)));
        }
        HudAction::OpenSpark => {
            let dpi = get_window_dpi(hwnd);
            let eff_w = BAR_UI
                .lock()
                .ok()
                .map(|ui| ui.cur_width.clamp(580, BAR_WIDTH))
                .unwrap_or(BAR_WIDTH);
            let bar_px_w = scale_px(eff_w, dpi);
            let bar_px_h = scale_px(bar_h, dpi);
            let work = query_nearest_work_rect(bar_x, bar_y, bar_px_w, bar_px_h);
            let (sx, sy) =
                compute_spark_popup_pos_dpi(bar_x, bar_y, bar_px_w, bar_px_h, dpi, work);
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

pub fn finish_drag_if_any(hwnd: HWND) {
    let (drag_opt, cur_x, cur_y, cur_width, is_minimized, dpi, shared_opt) = {
        let Ok(mut ui) = BAR_UI.lock() else {
            return;
        };
        let drag = ui.drag.take();
        (
            drag,
            ui.cur_x,
            ui.cur_y,
            ui.cur_width.clamp(580, BAR_WIDTH),
            ui.minimized,
            ui.cur_dpi,
            ui.shared.clone(),
        )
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
        clamp_to_visible_monitor_dpi(cur_x, cur_y, scale_px(cur_width, dpi), bar_px_h, dpi)
    };
    let pad_px = scale_px(SHADOW_PAD, dpi);
    if final_x != cur_x || final_y != cur_y {
        if let Ok(mut ui) = BAR_UI.lock() {
            ui.cur_x = final_x;
            ui.cur_y = final_y;
        }
        // SAFETY: Repositions `hwnd` without stealing focus (`SWP_NOACTIVATE`) after releasing `BAR_UI`.
        unsafe {
            let _ = SetWindowPos(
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
        let mini_x_off = (cur_width - MINI_BAR_WIDTH).max(0);
        let stored_x = if is_minimized {
            final_x - scale_px(mini_x_off, dpi)
        } else {
            final_x
        };
        let seq = stage_local_hud_pos(&shared, stored_x, final_y);
        fire_hud_position(shared, hwnd as usize, seq, stored_x, final_y);
    }
}
