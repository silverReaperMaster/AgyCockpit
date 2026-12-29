//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/active_chats_drawer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Closable Direct2D vertical drawer listing parallel active chats (configurable `10m` / `1h` / `4h` window with zero-focus-steal dropdown & scroll) with pure visual row selection, project name, color spine, running/age badge, and model pill (`Carbon` vs `Neon`/`Helium`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::d2d_renderer::{HudCanvas, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::layout::FlexRowRight;
use crate::sse_client::{HudActiveChatRow, HudTokenBurnDto, HudUnreadChatRow};
use crate::todo_drawer::{HudAction, HudHitBox};
use crate::win32_ffi::{RECT, parse_hex_color, rgb};

pub const MAX_VISIBLE_ACTIVE_CHAT_ROWS: usize = 8;
pub const ACTIVE_CHATS_HEADER_H: i32 = 34;
pub const ACTIVE_CHATS_ROW_H: i32 = 30;
pub const ACTIVE_CHATS_BOTTOM_PAD: i32 = 10;

/// Merged row shown inside the Active Chats drawer so unread chats outside the active window
/// (e.g. manually marked unread on an older thread) still surface and clear live in `agy-hud`.
pub struct DrawerChatRow<'a> {
    pub conversation_id: &'a str,
    pub project_id: &'a str,
    pub project_name: &'a str,
    pub spine_hex: &'a str,
    pub label: &'a str,
    pub model: &'a str,
    pub last_turn_age_secs: u64,
    pub is_carbon: bool,
    pub is_running: bool,
    pub recently_renamed: bool,
    pub cache_hit_pct: f64,
    pub is_bloated: bool,
    pub is_cold_cache: bool,
    pub is_unread: bool,
    pub marked_as_unread: bool,
    pub is_outside_window_unread: bool,
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn build_display_chat_rows<'a>(
    active_chats: &'a [HudActiveChatRow],
    unread_chats: &'a [HudUnreadChatRow],
) -> Vec<DrawerChatRow<'a>> {
    let now_ms = current_epoch_ms();
    let mut seen: HashSet<&'a str> = HashSet::with_capacity(active_chats.len());
    let mut out: Vec<DrawerChatRow<'a>> = Vec::with_capacity(active_chats.len() + unread_chats.len());

    let mut active_unread: Vec<DrawerChatRow<'a>> = Vec::new();
    let mut active_read: Vec<DrawerChatRow<'a>> = Vec::new();

    for c in active_chats {
        seen.insert(c.conversation_id.as_str());
        let row = DrawerChatRow {
            conversation_id: &c.conversation_id,
            project_id: &c.project_id,
            project_name: &c.project_name,
            spine_hex: &c.spine_hex,
            label: &c.label,
            model: &c.model,
            last_turn_age_secs: c.last_turn_age_secs,
            is_carbon: c.is_carbon,
            is_running: c.is_running,
            recently_renamed: c.recently_renamed,
            cache_hit_pct: c.cache_hit_pct,
            is_bloated: c.is_bloated,
            is_cold_cache: c.is_cold_cache,
            is_unread: c.is_unread,
            marked_as_unread: c.marked_as_unread,
            is_outside_window_unread: false,
        };
        if row.is_unread {
            active_unread.push(row);
        } else {
            active_read.push(row);
        }
    }

    // Surface all unread rows at the very top of the drawer (active-window unread first, then older unread)
    // so clicking `[N Unread]` in the HUD bar always reveals every unread thread at Row #1 without scrolling.
    out.extend(active_unread);

    for u in unread_chats {
        if !u.is_unread || seen.contains(u.conversation_id.as_str()) {
            continue;
        }
        let age_secs = u
            .last_modified_time_ms
            .filter(|&ms| ms > 0 && now_ms > ms)
            .map(|ms| ((now_ms - ms) / 1000) as u64)
            .unwrap_or(0);
        out.push(DrawerChatRow {
            conversation_id: &u.conversation_id,
            project_id: &u.project_id,
            project_name: &u.project_name,
            spine_hex: &u.spine_hex,
            label: &u.label,
            model: "",
            last_turn_age_secs: age_secs,
            is_carbon: false,
            is_running: u.is_running,
            recently_renamed: false,
            cache_hit_pct: 0.0,
            is_bloated: false,
            is_cold_cache: false,
            is_unread: true,
            marked_as_unread: u.marked_as_unread,
            is_outside_window_unread: true,
        });
    }

    out.extend(active_read);
    out
}

pub fn count_display_chat_rows(
    active_chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
) -> usize {
    let mut seen: HashSet<&str> = HashSet::with_capacity(active_chats.len());
    for c in active_chats {
        seen.insert(c.conversation_id.as_str());
    }
    let extra = unread_chats
        .iter()
        .filter(|u| u.is_unread && !seen.contains(u.conversation_id.as_str()))
        .count();
    active_chats.len() + extra
}

pub fn preset_short_label(mins: u64) -> &'static str {
    match mins {
        60 => "1h",
        240 => "4h",
        _ => "10m",
    }
}

pub fn preset_button_label(mins: u64) -> &'static str {
    match mins {
        60 => "1 hour ▾",
        240 => "4 hours ▾",
        _ => "10 min ▾",
    }
}

fn preset_empty_label(mins: u64) -> &'static str {
    match mins {
        60 => "1 hour",
        240 => "4 hours",
        _ => "10 minutes",
    }
}

pub fn compute_active_chats_drawer_height(
    chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
    dropdown_open: bool,
) -> i32 {
    let row_cnt = count_display_chat_rows(chats, unread_chats);
    let vis_rows = row_cnt.clamp(1, MAX_VISIBLE_ACTIVE_CHAT_ROWS) as i32;
    let normal = ACTIVE_CHATS_HEADER_H + vis_rows * ACTIVE_CHATS_ROW_H + ACTIVE_CHATS_BOTTOM_PAD;
    if dropdown_open {
        // Ensure the 3-item preset dropdown menu never clips even when 0–2 chats are visible.
        normal.max(ACTIVE_CHATS_HEADER_H + 3 * ACTIVE_CHATS_ROW_H + ACTIVE_CHATS_BOTTOM_PAD + 8)
    } else {
        normal
    }
}

fn format_age_short(secs: u64) -> String {
    if secs < 60 {
        "<1m".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    }
}

fn short_model_label(model: &str, is_carbon: bool) -> String {
    let low = model.to_ascii_lowercase();
    if is_carbon || low.contains("carbon") {
        "Carbon".to_string()
    } else if low.contains("neon") {
        "Neon".to_string()
    } else if low.contains("helium") {
        "Helium".to_string()
    } else if low.contains("hydrogen") {
        "Hydrogen".to_string()
    } else if low.contains("flash") {
        "Flash".to_string()
    } else if low.contains("pro") {
        "Pro".to_string()
    } else if model.trim().is_empty() {
        "Model".to_string()
    } else {
        model.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
    }
}

/// Strips a leading project color circle emoji (e.g. `🔵 `, `🟠 `, `🔴 `) because the row already renders a crisp color spine + project column.
fn strip_leading_color_emoji(label: &str) -> &str {
    let trimmed = label.trim_start();
    let mut chars = trimmed.chars();
    if let Some(first) = chars.next()
        && matches!(
            first,
            '🔵' | '🟠' | '🔴' | '🟢' | '🟣' | '🟡' | '🟤' | '⚪' | '⚫' | '🩵' | '🩷' | '🩶'
        )
    {
        return chars.as_str().trim_start();
    }
    trimmed
}

/// Returns true when a drawer chat row belongs to the current Main Priority Project.
fn is_main_project_row(chat: &DrawerChatRow<'_>, main_id: &str, main_name: &str) -> bool {
    let mid = main_id.trim();
    let mname = main_name.trim();
    if !mid.is_empty()
        && !chat.project_id.trim().is_empty()
        && chat.project_id.trim().eq_ignore_ascii_case(mid)
    {
        return true;
    }
    if !mname.is_empty() && !chat.project_name.trim().is_empty() {
        let cname = strip_leading_color_emoji(chat.project_name);
        let target = strip_leading_color_emoji(mname);
        if cname.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub fn paint_active_chats_drawer(
    canvas: &HudCanvas<'_>,
    ox: i32,
    width: i32,
    y_top: i32,
    chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
    unread_count: usize,
    token_burn: Option<&HudTokenBurnDto>,
    main_project_id: &str,
    main_project_name: &str,
    scroll: usize,
    dropdown_open: bool,
    selected_chat_id: Option<&str>,
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    // Subtle top separator
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + width - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.16),
        1.0,
    );

    let display_rows = build_display_chat_rows(chats, unread_chats);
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

    // Right controls: [✕] Close, [Preset ▾], and optional [▼][▲] when scrollable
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

    // Register dropdown menu hitboxes BEFORE row hitboxes so first-match hit testing gives the open menu priority.
    let menu_w = 108;
    let menu_left = (rc_preset.right - menu_w).max(ox + 10);
    let menu_top = hdr_y2 + 4;
    let menu_item_h = 26;
    let menu_pad = 4;
    let menu_rc = RECT {
        left: menu_left,
        top: menu_top,
        right: menu_left + menu_w,
        bottom: menu_top + menu_pad * 2 + menu_item_h * 3,
    };
    let mut menu_items: [(usize, RECT, u64, &str); 3] = [
        (0, RECT::default(), 10, "10 minutes"),
        (0, RECT::default(), 60, "1 hour"),
        (0, RECT::default(), 240, "4 hours"),
    ];
    if dropdown_open {
        for (i, item) in menu_items.iter_mut().enumerate() {
            let iy1 = menu_top + menu_pad + (i as i32) * menu_item_h;
            let irc = RECT {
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

    // Header title + live summary (+ active Main Priority Project tag when set)
    let has_main = !main_project_id.trim().is_empty() || !main_project_name.trim().is_empty();
    let main_lbl = if !main_project_name.trim().is_empty() {
        strip_leading_color_emoji(main_project_name)
    } else {
        main_project_id.trim()
    };
    let running_n = chats.iter().filter(|c| c.is_running).count();
    let short_win = preset_short_label(win_m);
    let unread_suffix = if unread_count > 0 {
        format!("  •  {unread_count} Unread")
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
        format!("Active Chats (≤{short_win})  •  {} Total  •  {running_n} Run{unread_suffix}  •  {start_n}–{end_n}{main_suffix}", chats.len())
    } else {
        format!("Active Chats (≤{short_win})  •  {} Total  •  {running_n} Running{unread_suffix}{main_suffix}", chats.len())
    };
    canvas.draw_text(
        RECT {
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
            RECT {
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
        for (idx, chat) in display_rows
            .iter()
            .skip(clamped_scroll)
            .take(MAX_VISIBLE_ACTIVE_CHAT_ROWS)
            .enumerate()
        {
            let ry1 = rows_top + (idx as i32) * ACTIVE_CHATS_ROW_H;
            let ry2 = ry1 + ACTIVE_CHATS_ROW_H - 2;

            let row_rc = RECT {
                left: ox + 10,
                top: ry1,
                right: ox + width - 10,
                bottom: ry2,
            };
            let idx_row_base = hits.len();
            let hovered = if chat.is_bloated {
                hover_idx == Some(idx_row_base + 1)
            } else {
                hover_idx == Some(idx_row_base)
            };
            let selected = selected_chat_id == Some(chat.conversation_id);
            let is_main = has_main && is_main_project_row(chat, main_project_id, main_project_name);
            let is_off_main = has_main && !is_main;

            let row_bg = if selected {
                Rgba::from_u8(23, 54, 92, 0.90)
            } else if hovered {
                Rgba::from_u8(28, 42, 66, 0.80)
            } else if chat.is_unread {
                Rgba::from_u8(18, 36, 62, 0.62)
            } else if idx % 2 == 0 {
                Rgba::from_u8(20, 28, 44, 0.50)
            } else {
                Rgba::from_u8(15, 22, 35, 0.35)
            };
            canvas.fill_rounded_rect(row_rc, 6.0, row_bg);
            if selected {
                canvas.stroke_rounded_rect(
                    row_rc,
                    6.0,
                    Rgba::from_u8(56, 189, 248, 0.95),
                    1.3,
                );
            } else if chat.is_unread {
                canvas.stroke_rounded_rect(
                    row_rc,
                    6.0,
                    Rgba::from_u8(56, 189, 248, 0.42),
                    1.0,
                );
            }

            // 3px (4px when selected) project color spine
            let spine_col =
                Rgba::from_colorref(parse_hex_color(chat.spine_hex, rgb(56, 189, 248)), 0.95);
            canvas.fill_rounded_rect(
                RECT {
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

            // Live running vs unread / recently-renamed (blue cue) vs recent dot
            let dot_col = if chat.is_running {
                Rgba::from_u8(74, 222, 128, 1.0)
            } else if chat.is_unread || chat.recently_renamed || selected {
                Rgba::from_u8(56, 189, 248, 1.0)
            } else {
                spine_col.with_alpha(0.80)
            };
            canvas.draw_glow_dot((ox + 25) as f32, (ry1 + ry2) as f32 * 0.5, 3.4, dot_col);

            // Right badges via FlexRowRight: [RUN / Age] + [Model] (or older unread badge)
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
                let model_lbl = short_model_label(chat.model, chat.is_carbon);
                let rc_model = rrow.take(66);
                let (m_bg, m_brd, m_fg) = if chat.is_carbon {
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

            if chat.is_unread {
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
            // Push full-row selection AFTER nested `/compact` pill so first-match hit testing hits `/compact` first.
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

            // Project name column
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
                RECT {
                    left: ox + 36,
                    top: ry1,
                    right: ox + 158,
                    bottom: ry2,
                },
                &proj_display,
                TextStyle::Bold,
                if is_main {
                    Rgba::from_u8(253, 224, 71, 1.0)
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

            // Chat title column
            let clean_title = strip_leading_color_emoji(chat.label);
            let display_title = if selected {
                format!("▸ {clean_title}")
            } else {
                clean_title.to_string()
            };
            canvas.draw_text(
                RECT {
                    left: ox + 164,
                    top: ry1,
                    right: rrow.remaining_right() - 8,
                    bottom: ry2,
                },
                &display_title,
                if chat.is_running || chat.is_unread || selected || is_main {
                    TextStyle::Bold
                } else {
                    TextStyle::Small
                },
                if chat.is_running || chat.is_unread || selected {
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

    // Paint the open Direct2D dropdown menu LAST so it sits cleanly above the chat rows.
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
                RECT {
                    left: irc.left + 6,
                    top: irc.top,
                    right: irc.right - 6,
                    bottom: irc.bottom,
                },
                &txt,
                if is_cur { TextStyle::Bold } else { TextStyle::Small },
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

#[cfg(test)]
mod tests {
    use super::{compute_active_chats_drawer_height, format_age_short, preset_short_label};

    #[test]
    fn format_age_short_uses_coarse_zero_hz_minute_and_hour_buckets() {
        assert_eq!(format_age_short(0), "<1m");
        assert_eq!(format_age_short(59), "<1m");
        assert_eq!(format_age_short(60), "1m");
        assert_eq!(format_age_short(590), "9m");
        assert_eq!(format_age_short(3600), "1h");
        assert_eq!(format_age_short(5400), "1h 30m");
        assert_eq!(format_age_short(12600), "3h 30m");
        assert_eq!(preset_short_label(10), "10m");
        assert_eq!(preset_short_label(60), "1h");
        assert_eq!(preset_short_label(240), "4h");
        assert!(compute_active_chats_drawer_height(&[], &[], true) >= 130);
    }

    #[test]
    fn display_rows_float_all_unread_chats_to_top_and_deduplicate() {
        let active = vec![
            super::HudActiveChatRow {
                conversation_id: "c_read".to_string(),
                is_unread: false,
                ..Default::default()
            },
            super::HudActiveChatRow {
                conversation_id: "c1".to_string(),
                is_unread: true,
                ..Default::default()
            },
        ];
        let unread = vec![
            super::HudUnreadChatRow {
                conversation_id: "c1".to_string(),
                is_unread: true,
                ..Default::default()
            },
            super::HudUnreadChatRow {
                conversation_id: "c2".to_string(),
                is_unread: true,
                marked_as_unread: true,
                ..Default::default()
            },
        ];
        assert_eq!(super::count_display_chat_rows(&active, &unread), 3);
        let rows = super::build_display_chat_rows(&active, &unread);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].conversation_id, "c1");
        assert!(rows[0].is_unread && !rows[0].is_outside_window_unread);
        assert_eq!(rows[1].conversation_id, "c2");
        assert!(rows[1].is_unread && rows[1].is_outside_window_unread && rows[1].marked_as_unread);
        assert_eq!(rows[2].conversation_id, "c_read");
        assert!(!rows[2].is_unread);
        assert!(
            compute_active_chats_drawer_height(&active, &unread, false)
                > compute_active_chats_drawer_height(&active, &[], false)
        );
    }
}
