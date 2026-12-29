//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/todo_drawer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Pinned toggleable `WS_EX_NOACTIVATE` Desktop HUD Todo Checklist Drawer with Direct2D vector checkboxes, bucket filters, mouse-wheel scrolling, and zero-focus-steal checkoffs.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use crate::d2d_renderer::{HudCanvas, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::layout::{ActiveDrawer, FlexRowRight};
use crate::sse_client::{HudTodoItemDto, HudTodosSnapshotDto};
use crate::win32_ffi::*;

pub const MAX_VISIBLE_TODO_ROWS: usize = 8;
pub const TODO_HEADER_H: i32 = 36;
pub const TODO_ROW_H: i32 = 30;
pub const TODO_BOTTOM_PAD: i32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TodoDrawerFilter {
    #[default]
    All,
    Top,
    Queue,
    Sparks,
    Done,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TodoDrawerState {
    pub active: ActiveDrawer,
    pub filter: TodoDrawerFilter,
    pub scroll: usize,
    pub active_chats_scroll: usize,
    pub active_window_dropdown_open: bool,
}

impl TodoDrawerState {
    pub fn is_open(self) -> bool {
        self.active.is_open()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HudAction {
    ToggleActiveChatsDrawer,
    OpenUnreadChats,
    ToggleBurn10mDrawer,
    SelectActiveChat(String),
    ToggleActiveChatChildren(String),
    ScrollActiveChats(i32),
    ToggleActiveWindowDropdown,
    SetActiveChatsWindow(u64),
    CloseDrawer,
    ToggleTodoDrawer,
    SetTodoFilter(TodoDrawerFilter),
    ScrollTodos(i32),
    ToggleTodoItem(String),
    CopyTodoText(String),
    PromoteTodoItem(String),
    DropTodoItem(String),
    ClearDoneTodos,
    LockFocusTodo(String, String),
    ClearFocus,
    OpenSpark,
    OpenHudMenu,
    ToggleMiniBar,
    ToggleAskExpand,
    ToggleTriageItem(String),
    CloseSelectedTriage(Vec<String>),
    ResolveAsk(String, &'static str, bool),
}

#[derive(Debug, Clone)]
pub struct HudHitBox {
    pub rect: RECT,
    pub action: HudAction,
}

/// Strips Markdown link URLs `(conversation://...)` (including nested `[WORK]`/`[DONE]` chat badges), `**bold**`, and backticks so HUD checklist rows read cleanly.
pub fn clean_hud_todo_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < chars.len() && depth > 0 {
                if chars[j] == '[' {
                    depth += 1;
                } else if chars[j] == ']' {
                    depth -= 1;
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth == 0
                && j + 1 < chars.len()
                && chars[j + 1] == '('
                && let Some(close_par) = chars[j + 2..].iter().position(|&c| c == ')')
            {
                let label: String = chars[i + 1..j].iter().collect();
                out.push_str(&label);
                i = j + 2 + close_par + 1;
                continue;
            }
        }
        if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            continue;
        }
        if chars[i] == '`' {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn collect_filtered_todos(
    todos: &HudTodosSnapshotDto,
    filter: TodoDrawerFilter,
) -> Vec<&HudTodoItemDto> {
    let mut out = Vec::new();
    match filter {
        TodoDrawerFilter::All => {
            out.extend(todos.top_focus.iter());
            out.extend(todos.queue.iter());
            out.extend(todos.sidetracks.iter());
            out.extend(todos.recent_done.iter().take(4));
        }
        TodoDrawerFilter::Top => out.extend(todos.top_focus.iter()),
        TodoDrawerFilter::Queue => out.extend(todos.queue.iter()),
        TodoDrawerFilter::Sparks => out.extend(todos.sidetracks.iter()),
        TodoDrawerFilter::Done => out.extend(todos.recent_done.iter()),
    }
    out
}

pub fn compute_todo_drawer_height(todos: &HudTodosSnapshotDto, filter: TodoDrawerFilter) -> i32 {
    let count = collect_filtered_todos(todos, filter).len();
    let vis_rows = count.clamp(1, MAX_VISIBLE_TODO_ROWS) as i32;
    TODO_HEADER_H + vis_rows * TODO_ROW_H + TODO_BOTTOM_PAD
}

#[allow(clippy::too_many_arguments)]
pub fn paint_todo_drawer(
    canvas: &HudCanvas<'_>,
    ox: i32,
    width: i32,
    y_top: i32,
    todos: &HudTodosSnapshotDto,
    drawer: TodoDrawerState,
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    // Subtle translucent separator line at top of drawer
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + width - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.16),
        1.0,
    );

    let items = collect_filtered_todos(todos, drawer.filter);
    let total = items.len();
    let max_scroll = total.saturating_sub(MAX_VISIBLE_TODO_ROWS);
    let scroll = drawer.scroll.min(max_scroll);

    // Filter tabs strip
    let active_open_total = todos.top_focus.len() + todos.queue.len() + todos.sidetracks.len();
    let tabs: [(TodoDrawerFilter, String, i32); 5] = [
        (TodoDrawerFilter::All, format!("All ({active_open_total})"), 74),
        (
            TodoDrawerFilter::Top,
            format!("🔥 Top ({}/{})", todos.top_focus.len(), todos.top_cap.max(3)),
            92,
        ),
        (
            TodoDrawerFilter::Queue,
            format!("📋 Queue ({})", todos.queue.len()),
            94,
        ),
        (
            TodoDrawerFilter::Sparks,
            format!("🧭 Sparks ({})", todos.sidetracks.len()),
            98,
        ),
        (
            TodoDrawerFilter::Done,
            format!("✓ Done ({})", todos.recent_done.len()),
            86,
        ),
    ];

    let hdr_y1 = y_top + 6;
    let hdr_y2 = y_top + 30;
    let mut cur_x = ox + 12;
    for (flt, label, btn_w) in tabs {
        let idx = hits.len();
        let rc = RECT {
            left: cur_x,
            top: hdr_y1,
            right: cur_x + btn_w,
            bottom: hdr_y2,
        };
        hits.push(HudHitBox {
            rect: rc,
            action: HudAction::SetTodoFilter(flt),
        });
        let active = drawer.filter == flt;
        let bg = if active {
            Rgba::from_u8(23, 52, 86, 0.92)
        } else if hover_idx == Some(idx) {
            Rgba::from_u8(30, 42, 64, 0.88)
        } else {
            Rgba::from_u8(18, 26, 40, 0.72)
        };
        let border = if active {
            Rgba::from_u8(56, 189, 248, 0.95)
        } else {
            Rgba::from_u8(71, 85, 105, 0.45)
        };
        let fg = if active {
            Rgba::from_u8(224, 242, 254, 1.0)
        } else {
            Rgba::from_u8(148, 163, 184, 0.95)
        };
        canvas.draw_pill_btn(
            rc,
            &label,
            bg,
            border,
            fg,
            if active { TextStyle::Bold } else { TextStyle::Small },
        );
        cur_x += btn_w + 5;
    }

    // Right controls on filter bar via FlexRowRight: [+ Add Todo], [Clear Done], [▲][▼]
    let mut rrow = FlexRowRight::new(ox + width - 12, hdr_y1, hdr_y2, 6);

    let idx_add = hits.len();
    let rc_add = rrow.take(80);
    hits.push(HudHitBox {
        rect: rc_add,
        action: HudAction::OpenSpark,
    });
    canvas.draw_pill_btn(
        rc_add,
        "+ Add Todo",
        if hover_idx == Some(idx_add) {
            Rgba::from_u8(28, 60, 96, 0.95)
        } else {
            Rgba::from_u8(18, 38, 64, 0.85)
        },
        Rgba::from_u8(56, 189, 248, 0.85),
        Rgba::from_u8(186, 230, 253, 1.0),
        TextStyle::Bold,
    );

    if drawer.filter == TodoDrawerFilter::Done && !todos.recent_done.is_empty() {
        let idx_clr = hits.len();
        let rc_clr = rrow.take(78);
        hits.push(HudHitBox {
            rect: rc_clr,
            action: HudAction::ClearDoneTodos,
        });
        canvas.draw_pill_btn(
            rc_clr,
            "Clear Done",
            if hover_idx == Some(idx_clr) {
                Rgba::from_u8(51, 65, 85, 0.92)
            } else {
                Rgba::from_u8(20, 28, 44, 0.78)
            },
            Rgba::from_u8(71, 85, 105, 0.65),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );
    }

    if total > MAX_VISIBLE_TODO_ROWS {
        let idx_dn = hits.len();
        let rc_dn = rrow.take(26);
        hits.push(HudHitBox {
            rect: rc_dn,
            action: HudAction::ScrollTodos(1),
        });
        canvas.draw_pill_btn(
            rc_dn,
            "▼",
            if hover_idx == Some(idx_dn) {
                Rgba::from_u8(40, 52, 72, 0.92)
            } else {
                Rgba::from_u8(20, 28, 44, 0.78)
            },
            Rgba::from_u8(71, 85, 105, 0.55),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );

        let idx_up = hits.len();
        let rc_up = rrow.take(26);
        hits.push(HudHitBox {
            rect: rc_up,
            action: HudAction::ScrollTodos(-1),
        });
        canvas.draw_pill_btn(
            rc_up,
            "▲",
            if hover_idx == Some(idx_up) {
                Rgba::from_u8(40, 52, 72, 0.92)
            } else {
                Rgba::from_u8(20, 28, 44, 0.78)
            },
            Rgba::from_u8(71, 85, 105, 0.55),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );

        let end_n = (scroll + MAX_VISIBLE_TODO_ROWS).min(total);
        let range_lbl = format!("{}-{} / {}", scroll + 1, end_n, total);
        let rc_rng = rrow.take(70);
        canvas.draw_text(
            rc_rng,
            &range_lbl,
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.90),
            TextAlign::Right,
            TextVAlign::Center,
            false,
            false,
        );
    }

    let rows_top = y_top + TODO_HEADER_H;
    if items.is_empty() {
        canvas.draw_text(
            RECT {
                left: ox + 16,
                top: rows_top,
                right: ox + width - 16,
                bottom: rows_top + TODO_ROW_H,
            },
            "✓ No items in this checklist bucket — click '+ Add Todo' or update via Antigravity MCP manage_todos.",
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.90),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
        return;
    }

    for (row_vis_idx, item) in items
        .into_iter()
        .skip(scroll)
        .take(MAX_VISIBLE_TODO_ROWS)
        .enumerate()
    {
        let ry1 = rows_top + (row_vis_idx as i32) * TODO_ROW_H;
        let ry2 = ry1 + TODO_ROW_H - 2;

        // Clean row text & clipboard payload (strips markdown URLs/bold, keeps [Project] prefix)
        let clean = clean_hud_todo_text(&item.text);
        let show_proj = item.source_kind == "sidetrack"
            || (!item.project_name.is_empty()
                && item.project_name != "Personal Queue"
                && !clean.starts_with(&format!("[{}]", item.project_name)));
        let copy_payload = if show_proj {
            format!("[{}] {clean}", item.project_name)
        } else {
            clean.clone()
        };

        let text_right = if item.done {
            ox + width - 74
        } else {
            ox + width - 130
        };

        // Checkbox-only hitbox
        let idx_chk = hits.len();
        let rc_chk_zone = RECT {
            left: ox + 14,
            top: ry1 + 2,
            right: ox + 40,
            bottom: ry2 - 2,
        };
        hits.push(HudHitBox {
            rect: rc_chk_zone,
            action: HudAction::ToggleTodoItem(item.id.clone()),
        });
        let chk_hovered = hover_idx == Some(idx_chk);

        // Text-body hitbox -> 1-click Copy to Clipboard
        let idx_text = hits.len();
        let rc_text_zone = RECT {
            left: ox + 42,
            top: ry1,
            right: text_right,
            bottom: ry2,
        };
        hits.push(HudHitBox {
            rect: rc_text_zone,
            action: HudAction::CopyTodoText(copy_payload.clone()),
        });
        let row_hovered = chk_hovered || hover_idx == Some(idx_text);

        let row_bg = if row_hovered {
            Rgba::from_u8(28, 42, 66, 0.78)
        } else if row_vis_idx % 2 == 0 {
            Rgba::from_u8(20, 28, 44, 0.50)
        } else {
            Rgba::from_u8(15, 22, 35, 0.35)
        };
        canvas.fill_rounded_rect(
            RECT {
                left: ox + 10,
                top: ry1,
                right: ox + width - 10,
                bottom: ry2,
            },
            6.0,
            row_bg,
        );

        // 3px rounded project color spine on left of row
        let spine_col = Rgba::from_colorref(parse_hex_color(&item.spine_hex, rgb(56, 189, 248)), 0.95);
        canvas.fill_rounded_rect(
            RECT {
                left: ox + 11,
                top: ry1 + 3,
                right: ox + 14,
                bottom: ry2 - 3,
            },
            1.5,
            spine_col,
        );

        // Vector checkbox (16x16)
        let chk_rc = RECT {
            left: ox + 20,
            top: ry1 + 6,
            right: ox + 36,
            bottom: ry1 + 22,
        };
        canvas.draw_checkbox(chk_rc, item.done, item.top_focus, chk_hovered);

        let prefix = if item.top_focus && !item.done {
            "🔥 "
        } else {
            ""
        };
        let line_txt = if show_proj {
            format!("{prefix}[{}]  {clean}", item.project_name)
        } else {
            format!("{prefix}{clean}")
        };
        let txt_fg = if item.done {
            Rgba::from_u8(100, 116, 139, 0.90)
        } else if item.top_focus {
            Rgba::from_u8(254, 243, 199, 1.0)
        } else {
            Rgba::from_u8(241, 245, 249, 0.96)
        };
        let txt_style = if item.done {
            TextStyle::Strike
        } else if item.top_focus {
            TextStyle::Bold
        } else {
            TextStyle::Small
        };
        canvas.draw_text(
            RECT {
                left: ox + 44,
                top: ry1,
                right: text_right - 4,
                bottom: ry2,
            },
            &line_txt,
            txt_style,
            txt_fg,
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        // Right quick action buttons via FlexRowRight: [🎯] [🔥] [📋] [✕]
        let mut arow = FlexRowRight::new(ox + width - 14, ry1 + 3, ry2 - 3, 4);

        let idx_drop = hits.len();
        let rc_drop = arow.take(24);
        hits.push(HudHitBox {
            rect: rc_drop,
            action: HudAction::DropTodoItem(item.id.clone()),
        });
        canvas.draw_pill_btn(
            rc_drop,
            "✕",
            if hover_idx == Some(idx_drop) {
                Rgba::from_u8(88, 30, 44, 0.95)
            } else {
                Rgba::from_u8(20, 28, 42, 0.72)
            },
            Rgba::from_u8(71, 85, 105, 0.48),
            Rgba::from_u8(148, 163, 184, 1.0),
            TextStyle::Small,
        );

        let idx_copy = hits.len();
        let rc_copy = arow.take(25);
        hits.push(HudHitBox {
            rect: rc_copy,
            action: HudAction::CopyTodoText(copy_payload),
        });
        canvas.draw_pill_btn(
            rc_copy,
            "📋",
            if hover_idx == Some(idx_copy) {
                Rgba::from_u8(24, 52, 82, 0.95)
            } else {
                Rgba::from_u8(20, 28, 42, 0.72)
            },
            if hover_idx == Some(idx_copy) {
                Rgba::from_u8(56, 189, 248, 0.90)
            } else {
                Rgba::from_u8(71, 85, 105, 0.48)
            },
            Rgba::from_u8(186, 230, 253, 1.0),
            TextStyle::Small,
        );

        if !item.done {
            let idx_top = hits.len();
            let rc_top = arow.take(25);
            hits.push(HudHitBox {
                rect: rc_top,
                action: HudAction::PromoteTodoItem(item.id.clone()),
            });
            canvas.draw_pill_btn(
                rc_top,
                "🔥",
                if item.top_focus {
                    Rgba::from_u8(68, 44, 16, 0.92)
                } else if hover_idx == Some(idx_top) {
                    Rgba::from_u8(38, 49, 68, 0.92)
                } else {
                    Rgba::from_u8(20, 28, 42, 0.72)
                },
                if item.top_focus {
                    Rgba::from_u8(245, 158, 11, 0.95)
                } else {
                    Rgba::from_u8(71, 85, 105, 0.48)
                },
                Rgba::from_u8(248, 250, 252, 1.0),
                TextStyle::Small,
            );

            let idx_foc = hits.len();
            let rc_foc = arow.take(25);
            hits.push(HudHitBox {
                rect: rc_foc,
                action: HudAction::LockFocusTodo(clean, item.project_name.clone()),
            });
            canvas.draw_pill_btn(
                rc_foc,
                "🎯",
                if hover_idx == Some(idx_foc) {
                    Rgba::from_u8(24, 52, 82, 0.95)
                } else {
                    Rgba::from_u8(20, 28, 42, 0.72)
                },
                Rgba::from_u8(71, 85, 105, 0.48),
                Rgba::from_u8(186, 230, 253, 1.0),
                TextStyle::Small,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_hud_todo_text_strips_markdown_conversation_urls_and_formatting() {
        let raw = "**[VectorCore]** Ship `open_todos` from [🔵 ⚡[WORK] MCP Todo List](conversation://231802e6-9771-4af7-8d82-97828ad20bc4) now";
        assert_eq!(
            clean_hud_todo_text(raw),
            "[VectorCore] Ship open_todos from 🔵 ⚡[WORK] MCP Todo List now"
        );
    }

    #[test]
    fn compute_drawer_height_scales_between_one_and_eight_rows() {
        let empty = HudTodosSnapshotDto::default();
        assert_eq!(
            compute_todo_drawer_height(&empty, TodoDrawerFilter::All),
            TODO_HEADER_H + TODO_ROW_H + TODO_BOTTOM_PAD
        );
    }
}
