//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/active_chats_drawer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable Active Chats vertical drawer painter (`10m` / `1h` / `4h` window dropdown, Main Priority Project star/`↪ SIDE` badges, `WAIT`/`UNREAD`/`RUN` states, and collapsible running child subagent rows).
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    crate::active_chats_data, crate::canvas, crate::hud_actions, crate::layout, crate::state_types
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Register open preset dropdown hitboxes before row hitboxes and paint the dropdown menu last so first-match hit-testing and z-order agree cleanly.
//!    - Never:     Never hardcode internal model codenames or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `paint_active_chats_drawer` stateless rendering pipeline over `HudPainter`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use crate::active_chats_data::{
    ACTIVE_CHATS_HEADER_H, ACTIVE_CHATS_ROW_H, DrawerChatRow, MAX_VISIBLE_ACTIVE_CHAT_ROWS,
    build_display_chat_rows, format_age_short, is_main_project_row, preset_button_label,
    preset_empty_label, preset_short_label, strip_leading_color_emoji,
};
use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::hud_actions::{HudAction, HudHitBox};
use crate::layout::FlexRowRight;
use crate::state_types::{
    HudActiveChatRow, HudTokenBurnDto, HudUnreadChatRow, short_model_label,
};

#[allow(clippy::too_many_arguments)]
fn paint_child_subrow(
    canvas: &dyn HudPainter,
    ox: i32,
    width: i32,
    ry1: i32,
    ry2: i32,
    chat: &DrawerChatRow<'_>,
    selected_chat_id: Option<&str>,
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    let sub_rc = Rect {
        left: ox + 26,
        top: ry1 + 1,
        right: ox + width - 10,
        bottom: ry2 - 1,
    };
    let idx_sub = hits.len();
    let sub_hov = hover_idx == Some(idx_sub);
    let selected = selected_chat_id == Some(chat.conversation_id);
    let mid_y = ((ry1 + ry2) as f32) * 0.5;
    canvas.draw_line(
        (ox + 16) as f32 + 0.5,
        ry1 as f32,
        (ox + 16) as f32 + 0.5,
        ry2 as f32,
        Rgba::from_u8(100, 116, 139, 0.45),
        1.0,
    );
    canvas.draw_line(
        (ox + 16) as f32 + 0.5,
        mid_y,
        (ox + 25) as f32,
        mid_y,
        Rgba::from_u8(100, 116, 139, 0.45),
        1.0,
    );
    let sub_bg = if selected {
        Rgba::from_u8(20, 46, 78, 0.85)
    } else if sub_hov {
        Rgba::from_u8(22, 34, 54, 0.78)
    } else {
        Rgba::from_u8(12, 19, 31, 0.58)
    };
    canvas.fill_rounded_rect(sub_rc, 5.0, sub_bg);
    if selected {
        canvas.stroke_rounded_rect(sub_rc, 5.0, Rgba::from_u8(56, 189, 248, 0.85), 1.0);
    }
    let dot_col = if chat.is_running {
        Rgba::from_u8(74, 222, 128, 0.92)
    } else {
        Rgba::from_u8(148, 163, 184, 0.65)
    };
    canvas.draw_glow_dot((ox + 36) as f32, mid_y, 2.5, dot_col);

    let mut rrow = FlexRowRight::new(ox + width - 16, ry1 + 4, ry2 - 4, 6);
    let rc_state = rrow.take(62);
    if chat.is_running {
        canvas.draw_badge_pill(
            rc_state,
            "RUN",
            Rgba::from_u8(16, 48, 34, 0.88),
            Rgba::from_u8(34, 197, 94, 0.80),
            Rgba::from_u8(134, 239, 172, 0.98),
            TextStyle::Small,
        );
    } else {
        let age_lbl = format_age_short(chat.last_turn_age_secs);
        canvas.draw_badge_pill(
            rc_state,
            &age_lbl,
            Rgba::from_u8(20, 28, 44, 0.76),
            Rgba::from_u8(71, 85, 105, 0.50),
            Rgba::from_u8(148, 163, 184, 0.90),
            TextStyle::Small,
        );
    }
    let model_lbl = short_model_label(chat.model, chat.is_frontier);
    let rc_model = rrow.take(66);
    let (m_bg, m_brd, m_fg) = if chat.is_frontier {
        (
            Rgba::from_u8(54, 38, 14, 0.86),
            Rgba::from_u8(245, 158, 11, 0.75),
            Rgba::from_u8(253, 230, 138, 0.96),
        )
    } else {
        (
            Rgba::from_u8(16, 36, 60, 0.84),
            Rgba::from_u8(56, 189, 248, 0.60),
            Rgba::from_u8(186, 230, 253, 0.96),
        )
    };
    canvas.draw_badge_pill(rc_model, &model_lbl, m_bg, m_brd, m_fg, TextStyle::Small);

    hits.push(HudHitBox {
        rect: sub_rc,
        action: HudAction::SelectActiveChat(chat.conversation_id.to_string()),
    });

    let agent_lbl = format!("↳ {}", chat.agent_name);
    canvas.draw_text(
        Rect {
            left: ox + 45,
            top: ry1,
            right: ox + 158,
            bottom: ry2,
        },
        &agent_lbl,
        TextStyle::Small,
        Rgba::from_u8(148, 163, 184, 0.90),
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    let clean_child_title = strip_leading_color_emoji(chat.label);
    canvas.draw_text(
        Rect {
            left: ox + 164,
            top: ry1,
            right: rrow.remaining_right() - 8,
            bottom: ry2,
        },
        clean_child_title,
        TextStyle::Small,
        Rgba::from_u8(203, 213, 225, 0.88),
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_active_chats_drawer(
    canvas: &dyn HudPainter,
    ox: i32,
    width: i32,
    y_top: i32,
    chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
    waiting_chats: &[HudUnreadChatRow],
    waiting_count: usize,
    token_burn: Option<&HudTokenBurnDto>,
    main_project_id: &str,
    main_project_name: &str,
    scroll: usize,
    dropdown_open: bool,
    selected_chat_id: Option<&str>,
    expanded_children_parents: &[String],
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + width - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.16),
        1.0,
    );

    let display_rows =
        build_display_chat_rows(chats, unread_chats, waiting_chats, expanded_children_parents);
    let hdr_y1 = y_top + 5;
    let hdr_y2 = y_top + 29;
    let total = display_rows.len();
    let max_scroll = total.saturating_sub(MAX_VISIBLE_ACTIVE_CHAT_ROWS);
    let clamped_scroll = scroll.min(max_scroll);
    let win_m = token_burn
        .map(|b| match b.active_window_mins {
            60 => 60,
            240 => 240,
            _ => 10,
        })
        .unwrap_or(10);

    let mut hrow = FlexRowRight::new(ox + width - 12, hdr_y1, hdr_y2, 6);

    let idx_close = hits.len();
    let rc_close = hrow.take(26);
    hits.push(HudHitBox {
        rect: rc_close,
        action: HudAction::CloseDrawer,
    });
    canvas.draw_pill_btn(
        rc_close,
        "✕",
        if hover_idx == Some(idx_close) {
            Rgba::from_u8(88, 30, 44, 0.95)
        } else {
            Rgba::from_u8(20, 28, 42, 0.78)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(148, 163, 184, 1.0),
        TextStyle::Small,
    );

    let idx_preset = hits.len();
    let rc_preset = hrow.take(86);
    hits.push(HudHitBox {
        rect: rc_preset,
        action: HudAction::ToggleActiveWindowDropdown,
    });
    let preset_lbl = if dropdown_open {
        match win_m {
            60 => "1 hour ▴",
            240 => "4 hours ▴",
            _ => "10 min ▴",
        }
    } else {
        preset_button_label(win_m)
    };
    canvas.draw_pill_btn(
        rc_preset,
        preset_lbl,
        if dropdown_open {
            Rgba::from_u8(23, 54, 90, 0.96)
        } else if hover_idx == Some(idx_preset) {
            Rgba::from_u8(30, 46, 72, 0.92)
        } else {
            Rgba::from_u8(18, 28, 44, 0.84)
        },
        if dropdown_open || hover_idx == Some(idx_preset) {
            Rgba::from_u8(56, 189, 248, 0.92)
        } else {
            Rgba::from_u8(71, 85, 105, 0.62)
        },
        if dropdown_open {
            Rgba::from_u8(224, 242, 254, 1.0)
        } else {
            Rgba::from_u8(203, 213, 225, 1.0)
        },
        TextStyle::Bold,
    );

    if total > MAX_VISIBLE_ACTIVE_CHAT_ROWS {
        let idx_dn = hits.len();
        let rc_dn = hrow.take(26);
        hits.push(HudHitBox {
            rect: rc_dn,
            action: HudAction::ScrollActiveChats(1),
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
        let rc_up = hrow.take(26);
        hits.push(HudHitBox {
            rect: rc_up,
            action: HudAction::ScrollActiveChats(-1),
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
    }

    let menu_w = 108;
    let menu_left = (rc_preset.right - menu_w).max(ox + 10);
    let menu_top = hdr_y2 + 4;
    let menu_item_h = 26;
    let menu_pad = 4;
    let menu_rc = Rect {
        left: menu_left,
        top: menu_top,
        right: menu_left + menu_w,
        bottom: menu_top + menu_pad * 2 + menu_item_h * 3,
    };
    let mut menu_items: [(usize, Rect, u64, &str); 3] = [
        (0, Rect::default(), 10, "10 minutes"),
        (0, Rect::default(), 60, "1 hour"),
        (0, Rect::default(), 240, "4 hours"),
    ];
    if dropdown_open {
        for (i, item) in menu_items.iter_mut().enumerate() {
            let iy1 = menu_top + menu_pad + (i as i32) * menu_item_h;
            let irc = Rect {
                left: menu_left + menu_pad,
                top: iy1,
                right: menu_left + menu_w - menu_pad,
                bottom: iy1 + menu_item_h - 2,
            };
            let hit_idx = hits.len();
            hits.push(HudHitBox {
                rect: irc,
                action: HudAction::SetActiveChatsWindow(item.2),
            });
            item.0 = hit_idx;
            item.1 = irc;
        }
    }

    let has_main = !main_project_id.trim().is_empty() || !main_project_name.trim().is_empty();
    let main_lbl = if !main_project_name.trim().is_empty() {
        strip_leading_color_emoji(main_project_name)
    } else {
        main_project_id.trim()
    };
    let running_n = chats.iter().filter(|c| c.is_running).count();
    let short_win = preset_short_label(win_m);
    let wait_suffix = if waiting_count > 0 {
        format!("  •  {waiting_count} Waiting")
    } else {
        String::new()
    };
    let non_wait_unread = unread_chats
        .iter()
        .filter(|u| u.is_unread && !u.is_waiting)
        .count();
    let unread_suffix = if non_wait_unread > 0 {
        format!("  •  {non_wait_unread} Unread")
    } else {
        String::new()
    };
    let main_suffix = if has_main {
        format!("  •  ★ {main_lbl}")
    } else {
        String::new()
    };
    let hdr_title = if total > MAX_VISIBLE_ACTIVE_CHAT_ROWS {
        let start_n = clamped_scroll + 1;
        let end_n = (clamped_scroll + MAX_VISIBLE_ACTIVE_CHAT_ROWS).min(total);
        format!(
            "Active Chats (≤{short_win})  •  {} Total  •  {running_n} Run{wait_suffix}{unread_suffix}  •  {start_n}–{end_n}{main_suffix}",
            chats.len()
        )
    } else {
        format!(
            "Active Chats (≤{short_win})  •  {} Total  •  {running_n} Running{wait_suffix}{unread_suffix}{main_suffix}",
            chats.len()
        )
    };
    canvas.draw_text(
        Rect {
            left: ox + 14,
            top: hdr_y1,
            right: hrow.remaining_right() - 8,
            bottom: hdr_y2,
        },
        &hdr_title,
        TextStyle::Bold,
        Rgba::from_u8(226, 232, 240, 0.98),
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    let rows_top = y_top + ACTIVE_CHATS_HEADER_H;
    if display_rows.is_empty() {
        let empty_msg = format!(
            "No active chats in the last {} — auto-updates live.",
            preset_empty_label(win_m)
        );
        canvas.draw_text(
            Rect {
                left: ox + 16,
                top: rows_top,
                right: ox + width - 16,
                bottom: rows_top + ACTIVE_CHATS_ROW_H,
            },
            &empty_msg,
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.90),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
    } else {
        let fallback_sky = Rgba::from_u8(56, 189, 248, 1.0);
        for (idx, chat) in display_rows
            .iter()
            .skip(clamped_scroll)
            .take(MAX_VISIBLE_ACTIVE_CHAT_ROWS)
            .enumerate()
        {
            let ry1 = rows_top + (idx as i32) * ACTIVE_CHATS_ROW_H;
            let ry2 = ry1 + ACTIVE_CHATS_ROW_H - 2;

            if chat.is_child_subrow {
                paint_child_subrow(
                    canvas,
                    ox,
                    width,
                    ry1,
                    ry2,
                    chat,
                    selected_chat_id,
                    hover_idx,
                    hits,
                );
                continue;
            }

            let row_rc = Rect {
                left: ox + 10,
                top: ry1,
                right: ox + width - 10,
                bottom: ry2,
            };
            let idx_row_base = hits.len();
            let has_child_btn = chat.running_child_count > 0;
            let nested_btns = usize::from(has_child_btn) + usize::from(chat.is_bloated);
            let hovered = hover_idx == Some(idx_row_base + nested_btns);
            let selected = selected_chat_id == Some(chat.conversation_id);
            let is_main = has_main && is_main_project_row(chat, main_project_id, main_project_name);
            let is_off_main = has_main && !is_main;

            let row_bg = if selected {
                Rgba::from_u8(23, 54, 92, 0.90)
            } else if hovered {
                Rgba::from_u8(28, 42, 66, 0.80)
            } else if chat.is_waiting && !chat.is_running {
                Rgba::from_u8(52, 34, 12, 0.58)
            } else if chat.is_unread {
                Rgba::from_u8(18, 36, 62, 0.62)
            } else if idx % 2 == 0 {
                Rgba::from_u8(20, 28, 44, 0.50)
            } else {
                Rgba::from_u8(15, 22, 35, 0.35)
            };
            canvas.fill_rounded_rect(row_rc, 6.0, row_bg);
            if selected {
                canvas.stroke_rounded_rect(row_rc, 6.0, Rgba::from_u8(56, 189, 248, 0.95), 1.3);
            } else if chat.is_waiting && !chat.is_running {
                canvas.stroke_rounded_rect(row_rc, 6.0, Rgba::from_u8(245, 158, 11, 0.52), 1.0);
            } else if chat.is_unread {
                canvas.stroke_rounded_rect(row_rc, 6.0, Rgba::from_u8(56, 189, 248, 0.42), 1.0);
            }

            let spine_col = Rgba::from_hex(chat.spine_hex, fallback_sky, 0.95);
            canvas.fill_rounded_rect(
                Rect {
                    left: ox + 11,
                    top: ry1 + 3,
                    right: ox + if selected { 15 } else { 14 },
                    bottom: ry2 - 3,
                },
                1.5,
                if selected {
                    Rgba::from_u8(56, 189, 248, 1.0)
                } else {
                    spine_col
                },
            );

            let dot_col = if chat.is_running {
                Rgba::from_u8(74, 222, 128, 1.0)
            } else if chat.is_waiting {
                Rgba::from_u8(251, 191, 36, 1.0)
            } else if chat.is_unread || chat.recently_renamed || selected {
                Rgba::from_u8(56, 189, 248, 1.0)
            } else {
                spine_col.with_alpha(0.80)
            };
            canvas.draw_glow_dot((ox + 25) as f32, (ry1 + ry2) as f32 * 0.5, 3.4, dot_col);

            let mut rrow = FlexRowRight::new(ox + width - 16, ry1 + 4, ry2 - 4, 6);

            let rc_state = rrow.take(62);
            if chat.is_running {
                canvas.draw_badge_pill(
                    rc_state,
                    "RUN",
                    Rgba::from_u8(16, 48, 34, 0.94),
                    Rgba::from_u8(34, 197, 94, 0.92),
                    Rgba::from_u8(134, 239, 172, 1.0),
                    TextStyle::Bold,
                );
            } else {
                let age_lbl = format_age_short(chat.last_turn_age_secs);
                canvas.draw_badge_pill(
                    rc_state,
                    &age_lbl,
                    Rgba::from_u8(20, 28, 44, 0.82),
                    Rgba::from_u8(71, 85, 105, 0.55),
                    Rgba::from_u8(148, 163, 184, 0.95),
                    TextStyle::Small,
                );
            }

            if !chat.is_outside_window_unread {
                let model_lbl = short_model_label(chat.model, chat.is_frontier);
                let rc_model = rrow.take(66);
                let (m_bg, m_brd, m_fg) = if chat.is_frontier {
                    (
                        Rgba::from_u8(54, 38, 14, 0.92),
                        Rgba::from_u8(245, 158, 11, 0.88),
                        Rgba::from_u8(253, 230, 138, 1.0),
                    )
                } else {
                    (
                        Rgba::from_u8(16, 36, 60, 0.90),
                        Rgba::from_u8(56, 189, 248, 0.72),
                        Rgba::from_u8(186, 230, 253, 1.0),
                    )
                };
                canvas.draw_badge_pill(rc_model, &model_lbl, m_bg, m_brd, m_fg, TextStyle::Small);
            }

            if chat.is_waiting && !chat.is_running {
                let rc_wait = rrow.take(62);
                canvas.draw_badge_pill(
                    rc_wait,
                    "WAIT",
                    Rgba::from_u8(180, 83, 9, 0.96),
                    Rgba::from_u8(253, 224, 71, 0.98),
                    Rgba::from_u8(255, 255, 255, 1.0),
                    TextStyle::Bold,
                );
            } else if chat.is_unread {
                let rc_unread = rrow.take(66);
                let border_col = if chat.marked_as_unread {
                    Rgba::from_u8(165, 243, 252, 1.0)
                } else {
                    Rgba::from_u8(186, 230, 253, 0.95)
                };
                canvas.draw_badge_pill(
                    rc_unread,
                    "UNREAD",
                    Rgba::from_u8(2, 132, 199, 0.96),
                    border_col,
                    Rgba::from_u8(255, 255, 255, 1.0),
                    TextStyle::Bold,
                );
            }

            if chat.is_bloated {
                let rc_bloat = rrow.take(66);
                let idx_bloat = hits.len();
                hits.push(HudHitBox {
                    rect: rc_bloat,
                    action: HudAction::CopyTodoText("/compact".to_string()),
                });
                let bloat_hov = hover_idx == Some(idx_bloat);
                canvas.draw_pill_btn(
                    rc_bloat,
                    "/compact",
                    if bloat_hov {
                        Rgba::from_u8(92, 54, 14, 0.96)
                    } else {
                        Rgba::from_u8(62, 36, 12, 0.90)
                    },
                    Rgba::from_u8(245, 158, 11, 0.90),
                    Rgba::from_u8(254, 240, 138, 1.0),
                    TextStyle::Small,
                );
            }

            if has_child_btn {
                let n = chat.running_child_count;
                let pill_w = if n >= 100 {
                    84
                } else if n >= 10 {
                    76
                } else {
                    70
                };
                let rc_child = rrow.take(pill_w);
                let idx_child = hits.len();
                hits.push(HudHitBox {
                    rect: rc_child,
                    action: HudAction::ToggleActiveChatChildren(chat.conversation_id.to_string()),
                });
                let child_hov = hover_idx == Some(idx_child);
                let child_lbl = format!(
                    "{} {} child",
                    if chat.children_expanded { "▾" } else { "▸" },
                    n
                );
                canvas.draw_pill_btn(
                    rc_child,
                    &child_lbl,
                    if chat.children_expanded {
                        Rgba::from_u8(23, 56, 94, 0.96)
                    } else if child_hov {
                        Rgba::from_u8(30, 48, 76, 0.94)
                    } else {
                        Rgba::from_u8(16, 36, 62, 0.90)
                    },
                    if chat.children_expanded || child_hov {
                        Rgba::from_u8(125, 211, 252, 0.96)
                    } else {
                        Rgba::from_u8(56, 189, 248, 0.78)
                    },
                    Rgba::from_u8(224, 242, 254, 1.0),
                    TextStyle::Bold,
                );
            }
            hits.push(HudHitBox {
                rect: row_rc,
                action: HudAction::SelectActiveChat(chat.conversation_id.to_string()),
            });

            if chat.is_cold_cache {
                let rc_cold = rrow.take(64);
                let cold_lbl = format!("COLD {:.0}%", chat.cache_hit_pct);
                canvas.draw_badge_pill(
                    rc_cold,
                    &cold_lbl,
                    Rgba::from_u8(68, 22, 30, 0.92),
                    Rgba::from_u8(248, 113, 113, 0.88),
                    Rgba::from_u8(254, 202, 202, 1.0),
                    TextStyle::Small,
                );
            }

            if is_off_main {
                let rc_side = rrow.take(58);
                canvas.draw_badge_pill(
                    rc_side,
                    "↪ SIDE",
                    Rgba::from_u8(54, 34, 12, 0.90),
                    Rgba::from_u8(245, 158, 11, 0.78),
                    Rgba::from_u8(253, 224, 71, 0.98),
                    TextStyle::Small,
                );
            }

            if chat.recently_renamed {
                let rc_ren = rrow.take(66);
                canvas.draw_badge_pill(
                    rc_ren,
                    "RENAMED",
                    Rgba::from_u8(16, 42, 74, 0.94),
                    Rgba::from_u8(56, 189, 248, 0.92),
                    Rgba::from_u8(186, 230, 253, 1.0),
                    TextStyle::Small,
                );
            }

            let base_proj = if chat.project_name.is_empty() {
                "—"
            } else {
                chat.project_name
            };
            let proj_display = if is_main {
                format!("★ {base_proj}")
            } else {
                base_proj.to_string()
            };
            canvas.draw_text(
                Rect {
                    left: ox + 36,
                    top: ry1,
                    right: ox + 158,
                    bottom: ry2,
                },
                &proj_display,
                TextStyle::Bold,
                if is_main {
                    Rgba::from_u8(253, 224, 71, 1.0)
                } else if chat.is_waiting && !chat.is_running {
                    Rgba::from_u8(253, 230, 138, 1.0)
                } else if selected || chat.is_unread {
                    Rgba::from_u8(186, 230, 253, 1.0)
                } else if is_off_main {
                    Rgba::from_u8(148, 163, 184, 0.76)
                } else {
                    Rgba::from_u8(148, 163, 184, 0.98)
                },
                TextAlign::Left,
                TextVAlign::Center,
                false,
                true,
            );

            let clean_title = strip_leading_color_emoji(chat.label);
            let display_title = if selected {
                format!("▸ {clean_title}")
            } else {
                clean_title.to_string()
            };
            canvas.draw_text(
                Rect {
                    left: ox + 164,
                    top: ry1,
                    right: rrow.remaining_right() - 8,
                    bottom: ry2,
                },
                &display_title,
                if chat.is_running || chat.is_waiting || chat.is_unread || selected || is_main {
                    TextStyle::Bold
                } else {
                    TextStyle::Small
                },
                if chat.is_running || chat.is_waiting || chat.is_unread || selected {
                    Rgba::from_u8(248, 250, 252, 1.0)
                } else if is_off_main {
                    Rgba::from_u8(203, 213, 225, 0.72)
                } else {
                    Rgba::from_u8(226, 232, 240, 0.94)
                },
                TextAlign::Left,
                TextVAlign::Center,
                false,
                true,
            );
        }
    }

    if dropdown_open {
        canvas.fill_rounded_rect(menu_rc, 8.0, Rgba::from_u8(11, 17, 29, 0.98));
        canvas.stroke_rounded_rect(menu_rc, 8.0, Rgba::from_u8(56, 189, 248, 0.80), 1.1);
        for &(hit_idx, irc, mins, label) in &menu_items {
            let is_cur = win_m == mins;
            let is_hov = hover_idx == Some(hit_idx);
            let bg = if is_cur {
                Rgba::from_u8(23, 56, 94, 0.95)
            } else if is_hov {
                Rgba::from_u8(30, 44, 68, 0.92)
            } else {
                Rgba::from_u8(15, 23, 38, 0.0)
            };
            canvas.fill_rounded_rect(irc, 5.0, bg);
            let txt = if is_cur {
                format!("✓ {label}")
            } else {
                format!("  {label}")
            };
            canvas.draw_text(
                Rect {
                    left: irc.left + 6,
                    top: irc.top,
                    right: irc.right - 6,
                    bottom: irc.bottom,
                },
                &txt,
                if is_cur {
                    TextStyle::Bold
                } else {
                    TextStyle::Small
                },
                if is_cur {
                    Rgba::from_u8(224, 242, 254, 1.0)
                } else {
                    Rgba::from_u8(203, 213, 225, 0.96)
                },
                TextAlign::Left,
                TextVAlign::Center,
                false,
                true,
            );
        }
    }
}
