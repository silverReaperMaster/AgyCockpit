//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/macos/mod.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   macOS AppKit `NSPanel` (`NSWindowStyleMaskNonactivatingPanel`) HUD backend implementing the 5-function platform facade (`run_hud_app`, `notify_hud_refresh`, `notify_hud_quit`, `notify_hud_hotswap`, `spawn_state_file_watcher`), `0 Hz` idle GCD wakeups, hover/click/drag/scroll dispatch, and live Retina PNG snapshot verification.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::*, serde_json, crate::{active_chats_data, ask_card_paint, bar_paint, burn_10m_drawer, canvas, hotswap, hud_actions, layout, sse_client, state_types, todo_drawer}, crate::platform::macos::cg_renderer
//!    - Prohibits: server/**, tokio, axum, webview runtimes, windows crate
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep `NSPanel` non-activating (`canBecomeKeyWindow = NO`), drop `MACOS_UI` mutex before AppKit frame/menu calls, hold `~/.agy-cockpit/hud.lock` via `File::try_lock`, and release it before hotswap respawn.
//!    - Never:     Never run a continuous animation timer (`0 Hz` idle) or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `MACOS_UI` main-thread interactive state, `CgCanvas` bridge callbacks, and `hud.lock` singleton lifetime.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & live macOS arm64 `NSPanel` run + Retina PNG verification.

pub mod cg_renderer;

use std::collections::HashSet;
use std::env;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::json;

use crate::active_chats_data::{
    MAX_VISIBLE_ACTIVE_CHAT_ROWS, compute_active_chats_drawer_height, count_display_chat_rows,
};
use crate::ask_card_paint::{AskCardUiState, compute_ask_card_height};
use crate::bar_paint::paint_hud_frame;
use crate::burn_10m_drawer::compute_burn_10m_drawer_height;
use crate::canvas::Rect;
use crate::hotswap::{self, ShadowWatchRuntime};
use crate::hud_actions::{
    HudAction, HudHitBox, TodoDrawerFilter, TodoDrawerState, tooltip_for_action,
};
use crate::layout::{ActiveDrawer, BAR_WIDTH, COLLAPSED_HEIGHT, MINI_BAR_WIDTH, SHADOW_PAD};
use crate::sse_client::{
    default_hud_state_path, fire_ask_resolution, fire_close_triage_selected, fire_focus_op,
    fire_hud_position, fire_set_active_chats_window, fire_todo_op, handle_hud_state_reload,
    http_request, prepare_watcher_startup, refresh_snapshot_into, spawn_sse_watcher,
    stage_and_fire_hud_minimized, stage_local_hud_pos,
};
use crate::state_types::{HudRuntimeState, SharedHudState};
use crate::todo_drawer::{
    MAX_VISIBLE_TODO_ROWS, collect_filtered_todos, compute_todo_drawer_height,
};

use self::cg_renderer::CgCanvas;

unsafe extern "C" {
    fn agy_macos_get_primary_work_area(
        left: *mut i32,
        top: *mut i32,
        right: *mut i32,
        bottom: *mut i32,
    );
    fn agy_macos_init_panel(x: i32, y: i32, w: i32, h: i32) -> usize;
    fn agy_macos_set_frame(x: i32, y: i32, w: i32, h: i32, visible: bool);
    fn agy_macos_set_needs_display();
    fn agy_macos_set_tooltip(utf8: *const u8, len: usize);
    fn agy_macos_show_context_menu(x: i32, y: i32, minimized: bool);
    fn agy_macos_copy_clipboard(utf8: *const u8, len: usize);
    fn agy_macos_capture_view_png(path_utf8: *const u8, path_len: usize) -> bool;
    fn agy_macos_run_event_loop();
    fn agy_macos_dispatch_refresh();
    fn agy_macos_dispatch_quit();
    fn agy_macos_dispatch_hotswap();
    fn agy_macos_schedule_after_ms(delay_ms: u64, cb: extern "C" fn());
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    start_cursor_x: i32,
    start_cursor_y: i32,
    start_win_x: i32,
    start_win_y: i32,
    moved: bool,
}

struct MacUiInner {
    shared: Option<SharedHudState>,
    window_token: usize,
    hit_boxes: Vec<HudHitBox>,
    hover_idx: Option<usize>,
    pressed_action: Option<HudAction>,
    drag: Option<DragState>,
    drawer: TodoDrawerState,
    selected_active_chat: Option<String>,
    expanded_active_children: Vec<String>,
    ask_ui: Option<AskCardUiState>,
    minimized: bool,
    cur_width: i32,
    cur_height: i32,
    cur_x: i32,
    cur_y: i32,
    clear_done_armed_until: Option<Instant>,
}

static MACOS_UI: Mutex<MacUiInner> = Mutex::new(MacUiInner {
    shared: None,
    window_token: 0,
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
    cur_width: BAR_WIDTH,
    cur_height: COLLAPSED_HEIGHT,
    cur_x: 24,
    cur_y: 40,
    clear_done_armed_until: None,
});

fn primary_work_area() -> Rect {
    let (mut left, mut top, mut right, mut bottom) = (0, 25, 1440, 900);
    // SAFETY: All four pointers reference valid stack-allocated `i32`s.
    unsafe {
        agy_macos_get_primary_work_area(&mut left, &mut top, &mut right, &mut bottom);
    }
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn default_mac_pos(work: Rect, bar_w: i32) -> (i32, i32) {
    let x = (work.right - bar_w - 20).max(work.left + 12);
    let y = work.top + 14;
    (x, y)
}

fn sync_ask_ui(ui: &mut MacUiInner, st: &HudRuntimeState) -> AskCardUiState {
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

fn compute_target_height(
    st: &HudRuntimeState,
    minimized: bool,
    drawer: TodoDrawerState,
    expanded_children: &[String],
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
                expanded_children,
                drawer.active_window_dropdown_open,
            )
        }
        ActiveDrawer::Burn10m => {
            base + compute_burn_10m_drawer_height(st.snapshot.token_burn.as_ref())
        }
        ActiveDrawer::None => base,
    }
}

fn sync_panel_geometry() {
    let work = primary_work_area();
    let frame_params = {
        let Ok(mut ui) = MACOS_UI.lock() else {
            return;
        };
        let Some(shared) = ui.shared.clone() else {
            return;
        };
        let Ok(st) = shared.lock() else {
            return;
        };
        if st.pending_hud_minimized.is_none() && st.connected && ui.drag.is_none() {
            ui.minimized = st.snapshot.focus.hud_minimized;
        }
        let ask_ui = sync_ask_ui(&mut ui, &st);
        let visible = st.snapshot.focus.hud_enabled || !st.connected;
        let max_w = (work.right - work.left - 24).max(MINI_BAR_WIDTH);
        let target_w = if ui.minimized {
            MINI_BAR_WIDTH.min(max_w)
        } else {
            BAR_WIDTH.min(max_w)
        };
        let target_h = compute_target_height(
            &st,
            ui.minimized,
            ui.drawer,
            &ui.expanded_active_children,
            &ask_ui,
            target_w,
        );
        let mut x = ui
            .cur_x
            .clamp(work.left + 8, (work.right - target_w - 8).max(work.left + 8));
        let mut y = ui
            .cur_y
            .clamp(work.top + 8, (work.bottom - target_h - 8).max(work.top + 8));
        if ui.drag.is_none() && st.snapshot.focus.hud_pos_configured {
            let rx = st.snapshot.focus.hud_x;
            let ry = st.snapshot.focus.hud_y;
            if rx >= work.left
                && rx + target_w <= work.right
                && ry >= work.top
                && ry + target_h <= work.bottom
            {
                x = rx;
                y = ry;
            }
        }
        ui.cur_width = target_w;
        ui.cur_height = target_h;
        ui.cur_x = x;
        ui.cur_y = y;
        (
            x - SHADOW_PAD,
            y - SHADOW_PAD,
            target_w + SHADOW_PAD * 2,
            target_h + SHADOW_PAD * 2,
            visible,
        )
    };
    // SAFETY: `MACOS_UI` lock is dropped before invoking AppKit frame update on the main thread.
    unsafe {
        agy_macos_set_frame(
            frame_params.0,
            frame_params.1,
            frame_params.2,
            frame_params.3,
            frame_params.4,
        );
    }
}

fn shared_and_token() -> Option<(SharedHudState, usize)> {
    let ui = MACOS_UI.lock().ok()?;
    Some((ui.shared.clone()?, ui.window_token))
}

fn dispatch_action(action: HudAction) {
    let mut needs_sync = true;
    match action {
        HudAction::ToggleMiniBar => {
            let (shared, token, next_min) = {
                let Ok(mut ui) = MACOS_UI.lock() else { return };
                ui.minimized = !ui.minimized;
                if ui.minimized {
                    ui.drawer.active = ActiveDrawer::None;
                }
                (ui.shared.clone(), ui.window_token, ui.minimized)
            };
            if let Some(s) = shared {
                stage_and_fire_hud_minimized(s, token, next_min);
            }
        }
        HudAction::ToggleTodoDrawer => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active = if ui.drawer.active == ActiveDrawer::Todos {
                    ActiveDrawer::None
                } else {
                    ActiveDrawer::Todos
                };
                ui.drawer.scroll = 0;
            }
        }
        HudAction::ToggleActiveChatsDrawer
        | HudAction::OpenWaitingChats
        | HudAction::OpenUnreadChats => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active = if ui.drawer.active == ActiveDrawer::ActiveChats {
                    ActiveDrawer::None
                } else {
                    ActiveDrawer::ActiveChats
                };
                ui.drawer.active_chats_scroll = 0;
                ui.drawer.active_window_dropdown_open = false;
            }
        }
        HudAction::ToggleBurn10mDrawer => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active = if ui.drawer.active == ActiveDrawer::Burn10m {
                    ActiveDrawer::None
                } else {
                    ActiveDrawer::Burn10m
                };
            }
        }
        HudAction::CloseDrawer => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active = ActiveDrawer::None;
                ui.drawer.active_window_dropdown_open = false;
            }
        }
        HudAction::SetTodoFilter(filter) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.filter = filter;
                ui.drawer.scroll = 0;
            }
        }
        HudAction::ScrollTodos(delta) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                let total = ui
                    .shared
                    .as_ref()
                    .and_then(|s| s.lock().ok())
                    .map(|st| collect_filtered_todos(&st.snapshot.todos, ui.drawer.filter).len())
                    .unwrap_or(0);
                let max_s = total.saturating_sub(MAX_VISIBLE_TODO_ROWS);
                ui.drawer.scroll =
                    (ui.drawer.scroll as i32 + delta).clamp(0, max_s as i32) as usize;
            }
        }
        HudAction::ScrollActiveChats(delta) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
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
                let max_s = total.saturating_sub(MAX_VISIBLE_ACTIVE_CHAT_ROWS);
                ui.drawer.active_chats_scroll = (ui.drawer.active_chats_scroll as i32 + delta)
                    .clamp(0, max_s as i32) as usize;
            }
        }
        HudAction::ToggleActiveWindowDropdown => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active_window_dropdown_open = !ui.drawer.active_window_dropdown_open;
            }
        }
        HudAction::SetActiveChatsWindow(mins) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.drawer.active_window_dropdown_open = false;
            }
            if let Some((shared, token)) = shared_and_token() {
                fire_set_active_chats_window(shared, token, mins);
            }
        }
        HudAction::SelectActiveChat(cid) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                ui.selected_active_chat = if ui.selected_active_chat.as_deref() == Some(cid.as_str())
                {
                    None
                } else {
                    Some(cid)
                };
            }
        }
        HudAction::ToggleActiveChatChildren(cid) => {
            if let Ok(mut ui) = MACOS_UI.lock() {
                if let Some(pos) = ui.expanded_active_children.iter().position(|id| id == &cid) {
                    ui.expanded_active_children.remove(pos);
                } else {
                    ui.expanded_active_children.push(cid);
                }
            }
        }
        HudAction::ToggleTodoItem(id) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_todo_op(shared, token, json!({ "op": "toggle_done", "item_id": id }), "");
            }
        }
        HudAction::PromoteTodoItem(id) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_todo_op(
                    shared,
                    token,
                    json!({ "op": "promote_top", "item_id": id }),
                    "★ Updated Top 3 Focus",
                );
            }
        }
        HudAction::DropTodoItem(id) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_todo_op(
                    shared,
                    token,
                    json!({ "op": "drop", "item_id": id }),
                    "✓ Dropped todo",
                );
            }
        }
        HudAction::ClearDoneTodos => {
            let confirmed = {
                let Ok(mut ui) = MACOS_UI.lock() else { return };
                let now = Instant::now();
                if ui.clear_done_armed_until.is_some_and(|t| now <= t) {
                    ui.clear_done_armed_until = None;
                    true
                } else {
                    ui.clear_done_armed_until = Some(now + Duration::from_secs(4));
                    false
                }
            };
            if confirmed && let Some((shared, token)) = shared_and_token() {
                fire_todo_op(
                    shared,
                    token,
                    json!({ "op": "clear_done" }),
                    "✓ Cleared completed todos",
                );
            }
        }
        HudAction::CopyTodoText(text) => {
            // SAFETY: `text.as_ptr()` is valid UTF-8 for `text.len()` bytes.
            unsafe {
                agy_macos_copy_clipboard(text.as_ptr(), text.len());
            }
            needs_sync = false;
        }
        HudAction::LockFocusTodo(id, text) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_focus_op(
                    shared,
                    token,
                    json!({ "op": "set_focus", "todo_id": id, "text": text }),
                    "✓ Locked North-Star Focus",
                );
            }
        }
        HudAction::ClearFocus => {
            if let Some((shared, token)) = shared_and_token() {
                fire_focus_op(shared, token, json!({ "op": "clear_focus" }), "Cleared focus");
            }
        }
        HudAction::ToggleAskExpand => {
            if let Ok(mut ui) = MACOS_UI.lock()
                && let Some(ask_ui) = ui.ask_ui.as_mut()
            {
                ask_ui.expanded = !ask_ui.expanded;
            }
        }
        HudAction::ToggleTriageItem(cid) => {
            if let Ok(mut ui) = MACOS_UI.lock()
                && let Some(ask_ui) = ui.ask_ui.as_mut()
                && !ask_ui.unchecked_triage.remove(&cid)
            {
                ask_ui.unchecked_triage.insert(cid);
            }
        }
        HudAction::CloseSelectedTriage(ids) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_close_triage_selected(shared, token, ids);
            }
        }
        HudAction::ResolveAsk(id, choice, is_hygiene) => {
            if let Some((shared, token)) = shared_and_token() {
                fire_ask_resolution(shared, token, id, choice, is_hygiene);
            }
        }
        HudAction::OpenHudMenu => {
            let (minimized, w) = MACOS_UI
                .lock()
                .map(|ui| (ui.minimized, ui.cur_width))
                .unwrap_or((false, BAR_WIDTH));
            // SAFETY: Invoked on main thread after dropping `MACOS_UI`.
            unsafe {
                agy_macos_show_context_menu(w - 20, COLLAPSED_HEIGHT, minimized);
            }
            needs_sync = false;
        }
        HudAction::OpenSpark => {
            needs_sync = false;
        }
    }
    if needs_sync {
        sync_panel_geometry();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_draw(cg_ctx: *mut c_void, width: i32, height: i32) {
    let Some(canvas) = CgCanvas::from_raw(cg_ctx) else {
        return;
    };
    let (state_snap, minimized, drawer, selected_chat, expanded_children, ask_ui, hover_idx) = {
        let Ok(ui) = MACOS_UI.lock() else {
            return;
        };
        let Some(shared) = ui.shared.as_ref() else {
            return;
        };
        let Ok(st) = shared.lock() else {
            return;
        };
        (
            st.clone(),
            ui.minimized,
            ui.drawer,
            ui.selected_active_chat.clone(),
            ui.expanded_active_children.clone(),
            ui.ask_ui.clone().unwrap_or_default(),
            ui.hover_idx,
        )
    };
    let hits = paint_hud_frame(
        &canvas,
        Rect {
            left: 0,
            top: 0,
            right: width.max(1),
            bottom: height.max(1),
        },
        &state_snap,
        minimized,
        drawer,
        selected_chat.as_deref(),
        &expanded_children,
        &ask_ui,
        hover_idx,
    );
    if let Ok(mut ui) = MACOS_UI.lock() {
        ui.hit_boxes = hits;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_mouse_down(x: i32, y: i32, screen_x: i32, screen_y: i32) {
    if let Ok(mut ui) = MACOS_UI.lock() {
        let hit = ui
            .hit_boxes
            .iter()
            .rev()
            .find(|h| h.rect.contains(x, y))
            .map(|h| h.action.clone());
        ui.pressed_action = hit.clone();
        if hit.is_none() {
            ui.drag = Some(DragState {
                start_cursor_x: screen_x,
                start_cursor_y: screen_y,
                start_win_x: ui.cur_x,
                start_win_y: ui.cur_y,
                moved: false,
            });
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_mouse_drag(screen_x: i32, screen_y: i32) {
    let next_pos = {
        let Ok(mut ui) = MACOS_UI.lock() else {
            return;
        };
        let Some(drag) = ui.drag.as_mut() else {
            return;
        };
        let dx = screen_x - drag.start_cursor_x;
        let dy = screen_y - drag.start_cursor_y;
        if dx.abs() > 2 || dy.abs() > 2 {
            drag.moved = true;
        }
        let nx = drag.start_win_x + dx;
        let ny = drag.start_win_y + dy;
        ui.cur_x = nx;
        ui.cur_y = ny;
        (
            nx - SHADOW_PAD,
            ny - SHADOW_PAD,
            ui.cur_width + SHADOW_PAD * 2,
            ui.cur_height + SHADOW_PAD * 2,
        )
    };
    // SAFETY: `MACOS_UI` lock dropped before AppKit frame update.
    unsafe {
        agy_macos_set_frame(next_pos.0, next_pos.1, next_pos.2, next_pos.3, true);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_mouse_up(x: i32, y: i32, _screen_x: i32, _screen_y: i32) {
    let (action_to_fire, moved_pos) = {
        let Ok(mut ui) = MACOS_UI.lock() else {
            return;
        };
        let drag = ui.drag.take();
        let pressed = ui.pressed_action.take();
        if let Some(d) = drag
            && d.moved
        {
            (None, Some((ui.shared.clone(), ui.window_token, ui.cur_x, ui.cur_y)))
        } else {
            let released = ui
                .hit_boxes
                .iter()
                .rev()
                .find(|h| h.rect.contains(x, y))
                .map(|h| h.action.clone());
            let act = match (pressed, released) {
                (Some(p), Some(r)) if p == r => Some(r),
                _ => None,
            };
            (act, None)
        }
    };
    if let Some((Some(shared), token, nx, ny)) = moved_pos {
        let seq = stage_local_hud_pos(&shared, nx, ny);
        fire_hud_position(shared, token, seq, nx, ny);
        return;
    }
    if let Some(act) = action_to_fire {
        dispatch_action(act);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_mouse_move(x: i32, y: i32) {
    let (changed, tip) = {
        let Ok(mut ui) = MACOS_UI.lock() else {
            return;
        };
        let next_idx = ui
            .hit_boxes
            .iter()
            .enumerate()
            .rev()
            .find(|(_, h)| h.rect.contains(x, y))
            .map(|(i, _)| i);
        let changed = ui.hover_idx != next_idx;
        ui.hover_idx = next_idx;
        let tip = next_idx
            .and_then(|i| ui.hit_boxes.get(i))
            .map(|h| tooltip_for_action(&h.action));
        (changed, tip)
    };
    if changed {
        // SAFETY: Main-thread AppKit tooltip and repaint calls after dropping `MACOS_UI`.
        unsafe {
            match tip {
                Some(t) => agy_macos_set_tooltip(t.as_ptr(), t.len()),
                None => agy_macos_set_tooltip(std::ptr::null(), 0),
            }
            agy_macos_set_needs_display();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_mouse_exit() {
    let changed = {
        let Ok(mut ui) = MACOS_UI.lock() else {
            return;
        };
        let was = ui.hover_idx.is_some();
        ui.hover_idx = None;
        was
    };
    if changed {
        // SAFETY: Main-thread AppKit tooltip clear and repaint after dropping `MACOS_UI`.
        unsafe {
            agy_macos_set_tooltip(std::ptr::null(), 0);
            agy_macos_set_needs_display();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_right_click(x: i32, y: i32) {
    let minimized = MACOS_UI.lock().map(|ui| ui.minimized).unwrap_or(false);
    // SAFETY: Main-thread AppKit popup menu after dropping `MACOS_UI`.
    unsafe {
        agy_macos_show_context_menu(x, y, minimized);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_scroll(delta_y: i32) {
    let active = MACOS_UI
        .lock()
        .map(|ui| ui.drawer.active)
        .unwrap_or(ActiveDrawer::None);
    match active {
        ActiveDrawer::Todos => dispatch_action(HudAction::ScrollTodos(delta_y)),
        ActiveDrawer::ActiveChats => dispatch_action(HudAction::ScrollActiveChats(delta_y)),
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_refresh() {
    sync_panel_geometry();
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_menu_action(action_id: i32) {
    match action_id {
        1 => dispatch_action(HudAction::ToggleMiniBar),
        2 => {
            let work = primary_work_area();
            let (nx, ny) = default_mac_pos(work, BAR_WIDTH);
            let target = if let Ok(mut ui) = MACOS_UI.lock() {
                ui.cur_x = nx;
                ui.cur_y = ny;
                ui.shared.clone().map(|s| (s, ui.window_token))
            } else {
                None
            };
            if let Some((s, token)) = target {
                let seq = stage_local_hud_pos(&s, nx, ny);
                fire_hud_position(s, token, seq, nx, ny);
            }
            sync_panel_geometry();
        }
        3 => notify_hud_quit(1),
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn agy_macos_on_hotswap_quit() {}

extern "C" fn scheduled_capture_cb() {
    if let Ok(path) = env::var("AGY_HUD_CAPTURE_PNG")
        && !path.is_empty()
    {
        // SAFETY: `path` bytes are valid UTF-8 for the synchronous PNG write call on the main thread.
        let ok = unsafe { agy_macos_capture_view_png(path.as_ptr(), path.len()) };
        eprintln!("agy-hud: captured live macOS NSPanel PNG ({path}): ok={ok}");
        if env::var("AGY_HUD_CAPTURE_QUIT").as_deref() == Ok("1") {
            notify_hud_quit(1);
        }
    }
}

pub fn notify_hud_refresh(_window_token: usize) {
    // SAFETY: `dispatch_async(dispatch_get_main_queue(), ...)` is thread-safe.
    unsafe {
        agy_macos_dispatch_refresh();
    }
}

pub fn notify_hud_quit(_window_token: usize) {
    // SAFETY: `dispatch_async(dispatch_get_main_queue(), ...)` is thread-safe.
    unsafe {
        agy_macos_dispatch_quit();
    }
}

pub fn notify_hud_hotswap(_window_token: usize) {
    // SAFETY: `dispatch_async(dispatch_get_main_queue(), ...)` is thread-safe.
    unsafe {
        agy_macos_dispatch_hotswap();
    }
}

pub fn spawn_state_file_watcher(shared: SharedHudState, window_token: usize, handoff: bool) {
    thread::spawn(move || {
        let state_path = default_hud_state_path();
        let mut startup_enable_pending = prepare_watcher_startup(&shared, window_token, handoff);
        let mut last_sig: Option<(u64, u128)> = None;
        loop {
            thread::sleep(Duration::from_millis(500));
            let sig = fs::metadata(&state_path).ok().map(|m| {
                let ns = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                (m.len(), ns)
            });
            if sig.is_some() && sig != last_sig {
                last_sig = sig;
                if handle_hud_state_reload(&shared, window_token, &mut startup_enable_pending) {
                    return;
                }
            }
        }
    });
}

pub fn run_hud_app(handoff: bool, shadow_rt: Option<ShadowWatchRuntime>) {
    let lock_path = default_hud_state_path()
        .parent()
        .map(|p| p.join("hud.lock"))
        .unwrap_or_else(|| PathBuf::from("hud.lock"));
    let attempts = if handoff { 35 } else { 1 };
    let mut singleton_lock = None;
    for attempt in 0..attempts {
        if let Some(guard) = super::acquire_hud_singleton_lock(&lock_path) {
            singleton_lock = Some(guard);
            break;
        }
        if attempt + 1 < attempts {
            thread::sleep(Duration::from_millis(80));
        }
    }
    let Some(singleton_lock) = singleton_lock else {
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
                Some(&json!({ "op": "set_hud", "hud_enabled": true })),
            );
        }
    }

    let work = primary_work_area();
    let (init_x, init_y) = default_mac_pos(work, BAR_WIDTH);

    // SAFETY: Initializes AppKit accessory application and non-activating `NSPanel` on the main thread.
    let token = unsafe {
        agy_macos_init_panel(
            init_x - SHADOW_PAD,
            init_y - SHADOW_PAD,
            BAR_WIDTH + SHADOW_PAD * 2,
            COLLAPSED_HEIGHT + SHADOW_PAD * 2,
        )
    };
    if token == 0 {
        return;
    }

    if let Ok(mut ui) = MACOS_UI.lock() {
        ui.shared = Some(shared.clone());
        ui.window_token = token;
        ui.cur_x = init_x;
        ui.cur_y = init_y;
        ui.cur_width = BAR_WIDTH;
        ui.cur_height = COLLAPSED_HEIGHT;
        if let Ok(open_drawer) = env::var("AGY_HUD_INITIAL_DRAWER") {
            match open_drawer.as_str() {
                "todos" => ui.drawer.active = ActiveDrawer::Todos,
                "active" => ui.drawer.active = ActiveDrawer::ActiveChats,
                "burn" => ui.drawer.active = ActiveDrawer::Burn10m,
                _ => {}
            }
        }
    }

    sync_panel_geometry();
    spawn_sse_watcher(shared, token, handoff);

    let pending_hotswap = Arc::new(Mutex::new(None));
    if let Some(rt) = shadow_rt {
        hotswap::spawn_rebuild_watcher(rt, token, pending_hotswap.clone());
    }

    if env::var("AGY_HUD_CAPTURE_PNG").is_ok_and(|p| !p.is_empty()) {
        let delay = env::var("AGY_HUD_CAPTURE_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(600);
        // SAFETY: Schedules a one-shot GCD main-queue callback to snapshot the live `NSPanel` view.
        unsafe {
            agy_macos_schedule_after_ms(delay, scheduled_capture_cb);
        }
    }

    // SAFETY: Runs the standard macOS main-thread `NSApplication` event loop until quit.
    unsafe {
        agy_macos_run_event_loop();
    }

    drop(singleton_lock);
    if let Ok(mut slot) = pending_hotswap.lock()
        && let Some(staged) = slot.take()
    {
        let _ = hotswap::spawn_shadow_hud(&staged.staged_exe, Some(&staged.source_exe), true);
    }
}
