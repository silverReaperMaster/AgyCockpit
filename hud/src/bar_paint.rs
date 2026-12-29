//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/bar_paint.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Direct2D/DirectWrite glass renderer for the Desktop North-Star HUD strip, right-to-left auto-laid-out pills, and Peek/Expanded `ask_architect` & `system_hygiene` cards.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::collections::HashSet;

use crate::active_chats_drawer::paint_active_chats_drawer;
use crate::bar_window::COLLAPSED_HEIGHT;
use crate::burn_10m_drawer::{BURN_10M_PILL_W, paint_burn_10m_drawer, paint_burn_10m_pill};
use crate::d2d_renderer::{HudCanvas, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::layout::{ActiveDrawer, FlexRowRight, SHADOW_PAD};
use crate::sse_client::{HudAskDto, HudRuntimeState};
use crate::todo_drawer::{HudAction, HudHitBox, TodoDrawerState, paint_todo_drawer};
use crate::win32_ffi::*;

pub const MAX_VISIBLE_TRIAGE_ROWS: usize = 8;
pub const TRIAGE_ROW_H: i32 = 26;
pub const PEEK_ASK_CARD_H: i32 = 132;

#[derive(Debug, Clone, Default)]
pub struct AskCardUiState {
    pub expanded: bool,
    pub active_ask_id: String,
    pub scroll: usize,
    pub unchecked_triage: HashSet<String>,
}

pub fn collect_ask_detail_lines(ask: &HudAskDto) -> Vec<String> {
    let mut lines = Vec::new();
    let ctx = ask.context_line.trim();
    if !ctx.is_empty() {
        lines.push(ctx.to_string());
    }
    for raw in ask.details.lines() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
        if lines.len() >= 6 {
            break;
        }
    }
    lines
}

pub fn compute_ask_card_height(ask: &HudAskDto, ask_ui: &AskCardUiState) -> i32 {
    if !ask_ui.expanded {
        return PEEK_ASK_CARD_H;
    }
    if ask.is_system_hygiene() {
        let vis_rows = ask.triage_items.len().clamp(1, MAX_VISIBLE_TRIAGE_ROWS) as i32;
        return 116 + vis_rows * TRIAGE_ROW_H;
    }
    let q_h = if ask.question.chars().count() > 86 || ask.question.contains('\n') {
        42
    } else {
        26
    };
    let detail_lines = collect_ask_detail_lines(ask);
    let detail_h = if detail_lines.is_empty() {
        0
    } else {
        (detail_lines.len() as i32) * 18 + 10
    };
    (134 + q_h + detail_h).clamp(168, 360)
}

#[allow(clippy::too_many_arguments)]
fn paint_ask_card(
    canvas: &HudCanvas<'_>,
    ox: i32,
    w: i32,
    y_top: i32,
    card_h: i32,
    ask: &HudAskDto,
    total_asks: usize,
    ask_ui: &AskCardUiState,
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    let is_hygiene = ask.is_system_hygiene();
    let is_live = ask.is_live_ask();
    let rec = ask.recommended_choice();
    let spine_col = if is_hygiene {
        Rgba::from_u8(20, 184, 166, 0.98)
    } else {
        Rgba::from_colorref(parse_hex_color(&ask.spine_hex, rgb(56, 189, 248)), 0.98)
    };

    // Horizontal separator below top 34px strip
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + w - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.16),
        1.0,
    );

    // L1 Header Strip (y_top + 6 .. y_top + 25)
    let hdr_y1 = y_top + 6;
    let hdr_y2 = y_top + 25;
    let hdr_cy = (hdr_y1 + hdr_y2) as f32 * 0.5;

    let mut hrow = FlexRowRight::new(ox + w - 12, hdr_y1 - 1, hdr_y2 + 1, 8);
    let idx_exp = hits.len();
    let exp_lbl = if ask_ui.expanded { "▴ Collapse" } else { "▾ Expand" };
    let rc_exp = hrow.take(86);
    hits.push(HudHitBox {
        rect: rc_exp,
        action: HudAction::ToggleAskExpand,
    });
    canvas.draw_pill_btn(
        rc_exp,
        exp_lbl,
        if hover_idx == Some(idx_exp) {
            Rgba::from_u8(34, 48, 74, 0.92)
        } else {
            Rgba::from_u8(20, 28, 44, 0.78)
        },
        Rgba::from_u8(71, 85, 105, 0.65),
        Rgba::from_u8(203, 213, 225, 1.0),
        TextStyle::Small,
    );

    if total_asks > 1 {
        let q_badge = format!("1 / {total_asks}");
        let mut q_rc = hrow.take(46);
        q_rc.top = hdr_y1;
        q_rc.bottom = hdr_y2;
        canvas.draw_badge_pill(
            q_rc,
            &q_badge,
            Rgba::from_u8(20, 30, 48, 0.85),
            Rgba::from_u8(71, 85, 105, 0.65),
            Rgba::from_u8(148, 163, 184, 1.0),
            TextStyle::Small,
        );
    }
    let hdr_right = hrow.remaining_right();

    // Left L1 status pill + glowing project dot + label
    let mut cur_x = ox + 14;
    if is_hygiene {
        let badge_rc = RECT {
            left: cur_x,
            top: hdr_y1,
            right: cur_x + 70,
            bottom: hdr_y2,
        };
        canvas.draw_badge_pill(
            badge_rc,
            "HYGIENE",
            Rgba::from_u8(14, 48, 46, 0.92),
            Rgba::from_u8(20, 184, 166, 0.95),
            Rgba::from_u8(94, 234, 212, 1.0),
            TextStyle::Bold,
        );
        cur_x = badge_rc.right + 10;

        let sub = if ask_ui.expanded {
            "Sidebar Close-Triage  •  Uncheck any thread to keep open"
        } else {
            "Sidebar Close-Triage  •  Untouched >= 1h (1-chat floor safe)"
        };
        canvas.draw_text(
            RECT {
                left: cur_x,
                top: hdr_y1,
                right: hdr_right,
                bottom: hdr_y2,
            },
            sub,
            TextStyle::Bold,
            Rgba::from_u8(148, 163, 184, 0.95),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
    } else if is_live {
        let badge_rc = RECT {
            left: cur_x,
            top: hdr_y1,
            right: cur_x + 94,
            bottom: hdr_y2,
        };
        canvas.draw_badge_pill(
            badge_rc,
            "  LIVE AGENT",
            Rgba::from_u8(14, 42, 68, 0.92),
            Rgba::from_u8(56, 189, 248, 0.95),
            Rgba::from_u8(125, 211, 252, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot((cur_x + 10) as f32, hdr_cy, 3.0, Rgba::from_u8(56, 189, 248, 1.0));
        cur_x = badge_rc.right + 12;

        canvas.draw_glow_dot(cur_x as f32, hdr_cy, 3.8, spine_col);
        cur_x += 10;

        let hdr_txt = format!("{}  •  1-click resumes turn", ask.project);
        canvas.draw_text(
            RECT {
                left: cur_x,
                top: hdr_y1,
                right: hdr_right,
                bottom: hdr_y2,
            },
            &hdr_txt,
            TextStyle::Bold,
            Rgba::from_u8(226, 232, 240, 1.0),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
    } else {
        let badge_rc = RECT {
            left: cur_x,
            top: hdr_y1,
            right: cur_x + 78,
            bottom: hdr_y2,
        };
        canvas.draw_badge_pill(
            badge_rc,
            "  PARKED",
            Rgba::from_u8(52, 36, 12, 0.92),
            Rgba::from_u8(245, 158, 11, 0.95),
            Rgba::from_u8(253, 230, 138, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_pause_icon(cur_x + 8, hdr_y1 + 5, Rgba::from_u8(253, 230, 138, 1.0));
        cur_x = badge_rc.right + 12;

        canvas.draw_glow_dot(cur_x as f32, hdr_cy, 3.8, spine_col);
        cur_x += 10;

        let hdr_txt = format!("{}  •  Saved decision", ask.project);
        canvas.draw_text(
            RECT {
                left: cur_x,
                top: hdr_y1,
                right: hdr_right,
                bottom: hdr_y2,
            },
            &hdr_txt,
            TextStyle::Bold,
            Rgba::from_u8(226, 232, 240, 1.0),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
    }

    let body_top = y_top + 28;
    let btn_bottom = y_top + card_h - 10;

    if is_hygiene {
        canvas.draw_text(
            RECT {
                left: ox + 14,
                top: body_top + 2,
                right: ox + w - 14,
                bottom: body_top + 24,
            },
            &ask.question,
            TextStyle::Title,
            Rgba::from_u8(248, 250, 252, 1.0),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        let btn_top = btn_bottom - 44;
        if ask_ui.expanded && !ask.triage_items.is_empty() {
            let list_top = body_top + 26;
            let total_items = ask.triage_items.len();
            let max_scroll = total_items.saturating_sub(MAX_VISIBLE_TRIAGE_ROWS);
            let scroll = ask_ui.scroll.min(max_scroll);

            for (vis_idx, item) in ask
                .triage_items
                .iter()
                .skip(scroll)
                .take(MAX_VISIBLE_TRIAGE_ROWS)
                .enumerate()
            {
                let ry1 = list_top + (vis_idx as i32) * TRIAGE_ROW_H;
                let ry2 = ry1 + TRIAGE_ROW_H - 2;
                let checked = !ask_ui.unchecked_triage.contains(&item.id);

                let idx_row = hits.len();
                let row_rc = RECT {
                    left: ox + 14,
                    top: ry1,
                    right: ox + w - 14,
                    bottom: ry2,
                };
                hits.push(HudHitBox {
                    rect: row_rc,
                    action: HudAction::ToggleTriageItem(item.id.clone()),
                });
                let hovered = hover_idx == Some(idx_row);

                let row_bg = if hovered {
                    Rgba::from_u8(28, 42, 66, 0.82)
                } else if vis_idx % 2 == 0 {
                    Rgba::from_u8(20, 28, 44, 0.50)
                } else {
                    Rgba::from_u8(15, 22, 35, 0.35)
                };
                canvas.fill_rounded_rect(row_rc, 5.0, row_bg);

                let chk_rc = RECT {
                    left: ox + 22,
                    top: ry1 + 4,
                    right: ox + 38,
                    bottom: ry1 + 20,
                };
                canvas.draw_checkbox(chk_rc, checked, false, hovered);

                let dot_col = Rgba::from_colorref(parse_hex_color(&item.spine_hex, rgb(56, 189, 248)), 0.98);
                canvas.draw_glow_dot((ox + 50) as f32, (ry1 + ry2) as f32 * 0.5, 3.5, dot_col);

                canvas.draw_text(
                    RECT {
                        left: ox + 60,
                        top: ry1,
                        right: ox + 174,
                        bottom: ry2,
                    },
                    &item.project_name,
                    TextStyle::Bold,
                    if checked {
                        Rgba::from_u8(148, 163, 184, 1.0)
                    } else {
                        Rgba::from_u8(100, 116, 139, 0.85)
                    },
                    TextAlign::Left,
                    TextVAlign::Center,
                    false,
                    true,
                );

                canvas.draw_text(
                    RECT {
                        left: ox + 180,
                        top: ry1,
                        right: ox + w - 138,
                        bottom: ry2,
                    },
                    &item.topic,
                    TextStyle::Small,
                    if checked {
                        Rgba::from_u8(241, 245, 249, 0.96)
                    } else {
                        Rgba::from_u8(100, 116, 139, 0.85)
                    },
                    TextAlign::Left,
                    TextVAlign::Center,
                    false,
                    true,
                );

                let (st_bg, st_brd, st_fg) = if item.status_code == "DONE" {
                    (
                        Rgba::from_u8(16, 42, 32, 0.90),
                        Rgba::from_u8(34, 197, 94, 0.85),
                        Rgba::from_u8(134, 239, 172, 1.0),
                    )
                } else {
                    (
                        Rgba::from_u8(20, 34, 54, 0.90),
                        Rgba::from_u8(71, 85, 105, 0.70),
                        Rgba::from_u8(186, 230, 253, 1.0),
                    )
                };
                canvas.draw_badge_pill(
                    RECT {
                        left: ox + w - 132,
                        top: ry1 + 3,
                        right: ox + w - 82,
                        bottom: ry2 - 3,
                    },
                    &item.status_code,
                    st_bg,
                    st_brd,
                    st_fg,
                    TextStyle::Small,
                );

                canvas.draw_text(
                    RECT {
                        left: ox + w - 78,
                        top: ry1,
                        right: ox + w - 20,
                        bottom: ry2,
                    },
                    &item.age_label,
                    TextStyle::Small,
                    Rgba::from_u8(148, 163, 184, 0.90),
                    TextAlign::Right,
                    TextVAlign::Center,
                    false,
                    true,
                );
            }
        } else {
            let chip_y1 = body_top + 27;
            let chip_y2 = body_top + 49;
            if !ask.triage_items.is_empty() {
                let mut cx = ox + 14;
                let show_n = ask.triage_items.len().min(3);
                let remaining = ask.triage_items.len().saturating_sub(show_n);
                let more_reserve = if remaining > 0 { 88 } else { 0 };
                let avail_w = w - 28 - more_reserve;
                let chip_w =
                    ((avail_w - (show_n as i32 - 1) * 8) / show_n as i32).clamp(160, 290);

                for item in ask.triage_items.iter().take(show_n) {
                    let c_rc = RECT {
                        left: cx,
                        top: chip_y1,
                        right: (cx + chip_w).min(ox + w - 14 - more_reserve),
                        bottom: chip_y2,
                    };
                    canvas.fill_rounded_rect(c_rc, 6.0, Rgba::from_u8(20, 29, 46, 0.80));
                    canvas.stroke_rounded_rect(c_rc, 6.0, Rgba::from_u8(56, 74, 102, 0.55), 1.0);

                    let dot_col = Rgba::from_colorref(parse_hex_color(&item.spine_hex, rgb(56, 189, 248)), 0.98);
                    canvas.draw_glow_dot((c_rc.left + 10) as f32, (chip_y1 + chip_y2) as f32 * 0.5, 3.3, dot_col);

                    let chip_txt = format!("{} ({} {})", item.topic, item.status_code, item.age_label);
                    canvas.draw_text(
                        RECT {
                            left: c_rc.left + 20,
                            top: chip_y1,
                            right: c_rc.right - 6,
                            bottom: chip_y2,
                        },
                        &chip_txt,
                        TextStyle::Small,
                        Rgba::from_u8(203, 213, 225, 0.95),
                        TextAlign::Left,
                        TextVAlign::Center,
                        false,
                        true,
                    );
                    cx = c_rc.right + 8;
                }
                if remaining > 0 {
                    let m_rc = RECT {
                        left: cx,
                        top: chip_y1,
                        right: ox + w - 14,
                        bottom: chip_y2,
                    };
                    canvas.draw_badge_pill(
                        m_rc,
                        &format!("+{remaining} more ▾"),
                        Rgba::from_u8(20, 32, 50, 0.88),
                        Rgba::from_u8(56, 189, 248, 0.85),
                        Rgba::from_u8(125, 211, 252, 1.0),
                        TextStyle::Small,
                    );
                }
            } else {
                canvas.draw_text(
                    RECT {
                        left: ox + 14,
                        top: chip_y1,
                        right: ox + w - 14,
                        bottom: chip_y2,
                    },
                    &ask.context_line,
                    TextStyle::Small,
                    Rgba::from_u8(148, 163, 184, 0.92),
                    TextAlign::Left,
                    TextVAlign::Center,
                    false,
                    true,
                );
            }
        }

        let total_n = ask.triage_items.len();
        let selected_ids: Vec<String> = ask
            .triage_items
            .iter()
            .filter(|i| !ask_ui.unchecked_triage.contains(&i.id))
            .map(|i| i.id.clone())
            .collect();
        let is_partial = total_n > 0 && selected_ids.len() < total_n;
        let primary_lbl = if is_partial {
            if selected_ids.is_empty() {
                "Select at least 1 thread above (or Snooze 4h)".to_string()
            } else {
                format!(
                    "Close Selected ({} / {}) & Archive (1-chat floor safe)",
                    selected_ids.len(),
                    total_n
                )
            }
        } else {
            ask.option_a.clone()
        };

        let (rc_a, rc_b) = compute_hygiene_btn_rects(ox, w, btn_top, btn_bottom);
        let idx_a = hits.len();
        let a_enabled = !(is_partial && selected_ids.is_empty());
        if a_enabled {
            let action_a = if is_partial {
                HudAction::CloseSelectedTriage(selected_ids)
            } else {
                HudAction::ResolveAsk(ask.ask_id.clone(), "a", true)
            };
            hits.push(HudHitBox {
                rect: rc_a,
                action: action_a,
            });
        }
        canvas.draw_multiline_btn(
            rc_a,
            if a_enabled {
                Some((
                    "REC",
                    Rgba::from_u8(14, 62, 56, 0.95),
                    Rgba::from_u8(94, 234, 212, 1.0),
                ))
            } else {
                None
            },
            &primary_lbl,
            if !a_enabled {
                Rgba::from_u8(20, 26, 36, 0.72)
            } else if hover_idx == Some(idx_a) {
                Rgba::from_u8(18, 70, 66, 0.95)
            } else {
                Rgba::from_u8(14, 48, 48, 0.88)
            },
            if a_enabled {
                Rgba::from_u8(20, 184, 166, 0.95)
            } else {
                Rgba::from_u8(51, 65, 85, 0.65)
            },
            if a_enabled {
                Rgba::from_u8(204, 251, 241, 1.0)
            } else {
                Rgba::from_u8(100, 116, 139, 0.90)
            },
            TextStyle::Bold,
            TextStyle::Bold,
        );

        let idx_b = hits.len();
        hits.push(HudHitBox {
            rect: rc_b,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), "b", true),
        });
        canvas.draw_multiline_btn(
            rc_b,
            None,
            &ask.option_b,
            if hover_idx == Some(idx_b) {
                Rgba::from_u8(40, 52, 72, 0.92)
            } else {
                Rgba::from_u8(22, 31, 48, 0.82)
            },
            Rgba::from_u8(71, 85, 105, 0.70),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Bold,
            TextStyle::Bold,
        );

        if !ask_ui.expanded {
            hits.push(HudHitBox {
                rect: RECT {
                    left: ox + 14,
                    top: body_top,
                    right: ox + w - 14,
                    bottom: btn_top - 4,
                },
                action: HudAction::ToggleAskExpand,
            });
        }
    } else if ask_ui.expanded {
        let q_h = if ask.question.chars().count() > 86 || ask.question.contains('\n') {
            42
        } else {
            26
        };
        canvas.draw_text(
            RECT {
                left: ox + 14,
                top: body_top + 2,
                right: ox + w - 14,
                bottom: body_top + 2 + q_h,
            },
            &ask.question,
            TextStyle::Title,
            Rgba::from_u8(248, 250, 252, 1.0),
            TextAlign::Left,
            TextVAlign::Top,
            true,
            true,
        );

        let detail_lines = collect_ask_detail_lines(ask);
        let mut cur_y = body_top + q_h + 6;
        if !detail_lines.is_empty() {
            let d_h = (detail_lines.len() as i32) * 18 + 4;
            canvas.fill_rounded_rect(
                RECT {
                    left: ox + 16,
                    top: cur_y,
                    right: ox + 19,
                    bottom: cur_y + d_h - 4,
                },
                1.5,
                spine_col,
            );

            for line in &detail_lines {
                canvas.draw_text(
                    RECT {
                        left: ox + 26,
                        top: cur_y,
                        right: ox + w - 14,
                        bottom: cur_y + 18,
                    },
                    line,
                    TextStyle::Small,
                    Rgba::from_u8(203, 213, 225, 0.94),
                    TextAlign::Left,
                    TextVAlign::Center,
                    false,
                    true,
                );
                cur_y += 18;
            }
        }

        let row_b_top = btn_bottom - 44;
        let row_a_top = row_b_top - 50;

        let idx_a = hits.len();
        let rc_a = RECT {
            left: ox + 14,
            top: row_a_top,
            right: ox + w - 14,
            bottom: row_a_top + 44,
        };
        hits.push(HudHitBox {
            rect: rc_a,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), "a", false),
        });
        let a_rec = rec == Some("a");
        canvas.draw_multiline_btn(
            rc_a,
            Some(if a_rec {
                (
                    "A REC",
                    Rgba::from_u8(14, 62, 92, 0.95),
                    Rgba::from_u8(125, 211, 252, 1.0),
                )
            } else {
                (
                    "A",
                    Rgba::from_u8(18, 42, 68, 0.95),
                    Rgba::from_u8(125, 211, 252, 1.0),
                )
            }),
            &ask.option_a,
            if hover_idx == Some(idx_a) {
                Rgba::from_u8(24, 62, 98, 0.95)
            } else {
                Rgba::from_u8(17, 38, 62, 0.88)
            },
            if a_rec {
                Rgba::from_u8(56, 189, 248, 0.95)
            } else {
                Rgba::from_u8(44, 114, 158, 0.80)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
            TextStyle::Bold,
            TextStyle::Bold,
        );

        let idx_b = hits.len();
        let rc_b = RECT {
            left: ox + 14,
            top: row_b_top,
            right: ox + w - 114,
            bottom: btn_bottom,
        };
        hits.push(HudHitBox {
            rect: rc_b,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), "b", false),
        });
        let b_rec = rec == Some("b");
        canvas.draw_multiline_btn(
            rc_b,
            Some(if b_rec {
                (
                    "B REC",
                    Rgba::from_u8(68, 32, 108, 0.95),
                    Rgba::from_u8(216, 180, 254, 1.0),
                )
            } else {
                (
                    "B",
                    Rgba::from_u8(44, 26, 74, 0.95),
                    Rgba::from_u8(216, 180, 254, 1.0),
                )
            }),
            &ask.option_b,
            if hover_idx == Some(idx_b) {
                Rgba::from_u8(58, 34, 92, 0.95)
            } else {
                Rgba::from_u8(34, 22, 58, 0.88)
            },
            if b_rec {
                Rgba::from_u8(192, 132, 252, 0.95)
            } else {
                Rgba::from_u8(126, 74, 184, 0.80)
            },
            Rgba::from_u8(243, 232, 255, 1.0),
            TextStyle::Bold,
            TextStyle::Bold,
        );

        let idx_p = hits.len();
        let rc_p = RECT {
            left: ox + w - 104,
            top: row_b_top,
            right: ox + w - 14,
            bottom: btn_bottom,
        };
        let (p_lbl, p_choice) = if is_live {
            ("Park", "park")
        } else {
            ("Dismiss", "dismiss")
        };
        hits.push(HudHitBox {
            rect: rc_p,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), p_choice, false),
        });
        canvas.draw_pill_btn(
            rc_p,
            p_lbl,
            if hover_idx == Some(idx_p) {
                Rgba::from_u8(51, 65, 85, 0.92)
            } else {
                Rgba::from_u8(22, 30, 46, 0.82)
            },
            Rgba::from_u8(71, 85, 105, 0.70),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Bold,
        );
    } else {
        canvas.draw_text(
            RECT {
                left: ox + 14,
                top: body_top + 2,
                right: ox + w - 14,
                bottom: body_top + 26,
            },
            &ask.question,
            TextStyle::Title,
            Rgba::from_u8(248, 250, 252, 1.0),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        let detail_lines = collect_ask_detail_lines(ask);
        if !detail_lines.is_empty() {
            let preview = if detail_lines.len() > 1 {
                format!(
                    "{}  (+{} lines — click to expand)",
                    detail_lines[0],
                    detail_lines.len() - 1
                )
            } else {
                detail_lines[0].clone()
            };
            canvas.draw_text(
                RECT {
                    left: ox + 14,
                    top: body_top + 27,
                    right: ox + w - 14,
                    bottom: body_top + 46,
                },
                &preview,
                TextStyle::Small,
                Rgba::from_u8(148, 163, 184, 0.92),
                TextAlign::Left,
                TextVAlign::Center,
                false,
                true,
            );
        }

        let btn_top = btn_bottom - 46;
        let (rc_a, rc_b, rc_p) = compute_peek_ask_btn_rects(ox, w, btn_top, btn_bottom);
        let idx_a = hits.len();
        hits.push(HudHitBox {
            rect: rc_a,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), "a", false),
        });
        let a_rec = rec == Some("a");
        canvas.draw_multiline_btn(
            rc_a,
            Some(if a_rec {
                (
                    "A REC",
                    Rgba::from_u8(14, 62, 92, 0.95),
                    Rgba::from_u8(125, 211, 252, 1.0),
                )
            } else {
                (
                    "A",
                    Rgba::from_u8(18, 42, 68, 0.95),
                    Rgba::from_u8(125, 211, 252, 1.0),
                )
            }),
            &ask.option_a,
            if hover_idx == Some(idx_a) {
                Rgba::from_u8(24, 62, 98, 0.95)
            } else {
                Rgba::from_u8(17, 38, 62, 0.88)
            },
            if a_rec {
                Rgba::from_u8(56, 189, 248, 0.95)
            } else {
                Rgba::from_u8(44, 114, 158, 0.80)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
            TextStyle::Bold,
            TextStyle::Bold,
        );

        let idx_b = hits.len();
        hits.push(HudHitBox {
            rect: rc_b,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), "b", false),
        });
        let b_rec = rec == Some("b");
        canvas.draw_multiline_btn(
            rc_b,
            Some(if b_rec {
                (
                    "B REC",
                    Rgba::from_u8(68, 32, 108, 0.95),
                    Rgba::from_u8(216, 180, 254, 1.0),
                )
            } else {
                (
                    "B",
                    Rgba::from_u8(44, 26, 74, 0.95),
                    Rgba::from_u8(216, 180, 254, 1.0),
                )
            }),
            &ask.option_b,
            if hover_idx == Some(idx_b) {
                Rgba::from_u8(58, 34, 92, 0.95)
            } else {
                Rgba::from_u8(34, 22, 58, 0.88)
            },
            if b_rec {
                Rgba::from_u8(192, 132, 252, 0.95)
            } else {
                Rgba::from_u8(126, 74, 184, 0.80)
            },
            Rgba::from_u8(243, 232, 255, 1.0),
            TextStyle::Bold,
            TextStyle::Bold,
        );

        let idx_p = hits.len();
        let (p_lbl, p_choice) = if is_live {
            ("Park", "park")
        } else {
            ("Dismiss", "dismiss")
        };
        hits.push(HudHitBox {
            rect: rc_p,
            action: HudAction::ResolveAsk(ask.ask_id.clone(), p_choice, false),
        });
        canvas.draw_pill_btn(
            rc_p,
            p_lbl,
            if hover_idx == Some(idx_p) {
                Rgba::from_u8(51, 65, 85, 0.92)
            } else {
                Rgba::from_u8(22, 30, 46, 0.82)
            },
            Rgba::from_u8(71, 85, 105, 0.70),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Bold,
        );

        hits.push(HudHitBox {
            rect: RECT {
                left: ox + 14,
                top: body_top,
                right: ox + w - 14,
                bottom: btn_top - 4,
            },
            action: HudAction::ToggleAskExpand,
        });
    }
}

fn compute_hygiene_btn_rects(ox: i32, w: i32, top: i32, bottom: i32) -> (RECT, RECT) {
    let inner_w = (w - 28).max(200);
    let a_w = ((inner_w - 10) * 63) / 100;
    let rc_a = RECT { left: ox + 14, top, right: ox + 14 + a_w, bottom };
    let rc_b = RECT { left: rc_a.right + 10, top, right: ox + w - 14, bottom };
    (rc_a, rc_b)
}

fn compute_peek_ask_btn_rects(ox: i32, w: i32, top: i32, bottom: i32) -> (RECT, RECT, RECT) {
    let park_w = 82;
    let avail = (w - 28 - park_w - 18).max(160);
    let a_w = avail / 2;
    let b_w = avail - a_w;
    let rc_a = RECT { left: ox + 14, top, right: ox + 14 + a_w, bottom };
    let rc_b = RECT { left: rc_a.right + 10, top, right: rc_a.right + 10 + b_w, bottom };
    let rc_p = RECT { left: rc_b.right + 8, top, right: ox + w - 14, bottom };
    (rc_a, rc_b, rc_p)
}

#[allow(clippy::too_many_arguments)]
pub fn paint_hud_frame(
    canvas: &HudCanvas<'_>,
    client: RECT,
    state_snap: &HudRuntimeState,
    minimized: bool,
    drawer: TodoDrawerState,
    selected_active_chat: Option<&str>,
    ask_ui: &AskCardUiState,
    hover_idx: Option<usize>,
) -> Vec<HudHitBox> {
    let win_w = (client.right - client.left).max(1);
    let win_h = (client.bottom - client.top).max(1);
    let ox = SHADOW_PAD;
    let oy = SHADOW_PAD;
    let w = (win_w - SHADOW_PAD * 2).max(1);
    let h = (win_h - SHADOW_PAD * 2).max(1);
    let mut new_hits: Vec<HudHitBox> = Vec::new();

    let top_ask: Option<&HudAskDto> = state_snap.snapshot.asks.first();
    let border_col = if let Some(a) = top_ask {
        if a.is_system_hygiene() {
            Rgba::from_u8(20, 184, 166, 0.82)
        } else if a.is_live_ask() {
            Rgba::from_u8(56, 189, 248, 0.85)
        } else {
            Rgba::from_u8(245, 158, 11, 0.82)
        }
    } else if drawer.is_open() {
        Rgba::from_u8(56, 189, 248, 0.78)
    } else {
        Rgba::from_u8(148, 163, 184, 0.24)
    };

    let spine_col = top_ask
        .map(|a| {
            if a.is_system_hygiene() {
                Rgba::from_u8(20, 184, 166, 0.98)
            } else {
                Rgba::from_colorref(parse_hex_color(&a.spine_hex, rgb(56, 189, 248)), 0.98)
            }
        })
        .unwrap_or_else(|| Rgba::from_u8(56, 189, 248, 0.95));

    let card_rc = RECT {
        left: ox,
        top: oy,
        right: ox + w,
        bottom: oy + h,
    };
    let card_radius = if minimized || (!drawer.is_open() && top_ask.is_none()) {
        11.0
    } else {
        12.0
    };
    canvas.draw_glass_card(
        card_rc,
        card_radius,
        Rgba::from_u8(11, 16, 26, 0.91),
        border_col,
        spine_col,
    );

    canvas.draw_grip_dots(ox + 10, oy + 12, Rgba::from_u8(148, 163, 184, 0.55));

    if minimized {
        let unread_n = state_snap.snapshot.unread_count;
        let c_short = match &state_snap.snapshot.token_burn {
            Some(b) => {
                let cap = if b.carbon_chat_cap == 0 { 2 } else { b.carbon_chat_cap };
                let act = b.active_chats_10m.max(b.active_carbon_count);
                if b.status == "RED_CARBON_ALARM" {
                    format!("A:{act} • !C:{}/{}", b.active_carbon_count, cap)
                } else if unread_n > 0 {
                    format!("{unread_n} Unread • A:{act}")
                } else {
                    format!("A:{act} • C:{}/{}", b.active_carbon_count, cap)
                }
            }
            None if unread_n > 0 => format!("{unread_n} Unread"),
            None => "A:… • C:…".to_string(),
        };
        let (dot_col, mini_fg, mini_lbl) = if !state_snap.last_feedback.is_empty() {
            (
                Rgba::from_u8(74, 222, 128, 1.0),
                Rgba::from_u8(74, 222, 128, 1.0),
                state_snap.last_feedback.clone(),
            )
        } else if !state_snap.connected {
            (
                Rgba::from_u8(251, 191, 36, 1.0),
                Rgba::from_u8(251, 191, 36, 1.0),
                format!("HUD :{}…", crate::sse_client::current_server_port()),
            )
        } else if let Some(a) = top_ask {
            let fg = if a.is_live_ask() {
                Rgba::from_u8(125, 211, 252, 1.0)
            } else {
                Rgba::from_u8(253, 230, 138, 1.0)
            };
            let n = state_snap.snapshot.asks.len();
            let noun = if n == 1 { "Ask" } else { "Asks" };
            let prefix = if a.is_live_ask() { "⚡ " } else { "" };
            (spine_col, fg, format!("{prefix}{n} {noun} waiting"))
        } else {
            let dot = if state_snap
                .snapshot
                .token_burn
                .as_ref()
                .is_some_and(|b| b.status == "RED_CARBON_ALARM")
            {
                Rgba::from_u8(239, 68, 68, 1.0)
            } else {
                Rgba::from_u8(56, 189, 248, 1.0)
            };
            (dot, Rgba::from_u8(203, 213, 225, 1.0), c_short)
        };

        canvas.draw_glow_dot((ox + 24) as f32, (oy + 17) as f32, 3.8, dot_col);
        canvas.draw_text(
            RECT {
                left: ox + 34,
                top: oy,
                right: ox + 150,
                bottom: oy + COLLAPSED_HEIGHT,
            },
            &mini_lbl,
            TextStyle::Bold,
            mini_fg,
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        let idx_exp = new_hits.len();
        let rc_exp = RECT {
            left: ox + 154,
            top: oy + 5,
            right: ox + w - 6,
            bottom: oy + 29,
        };
        new_hits.push(HudHitBox {
            rect: rc_exp,
            action: HudAction::ToggleMiniBar,
        });
        canvas.draw_pill_btn(
            rc_exp,
            "□",
            if hover_idx == Some(idx_exp) {
                Rgba::from_u8(30, 58, 95, 0.95)
            } else {
                Rgba::from_u8(20, 30, 48, 0.82)
            },
            if top_ask.is_some() || hover_idx == Some(idx_exp) {
                Rgba::from_u8(56, 189, 248, 0.90)
            } else {
                Rgba::from_u8(71, 85, 105, 0.65)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
            TextStyle::Bold,
        );
        return new_hits;
    }

    // Right-to-left auto-laid-out action strip (zero hardcoded x pixel math)
    let mut top_row = FlexRowRight::new(ox + w - 6, oy + 5, oy + 29, 6);

    // [⚙] Settings / Monitor / Quit Menu button
    let idx_menu = new_hits.len();
    let rc_menu = top_row.take(28);
    new_hits.push(HudHitBox {
        rect: rc_menu,
        action: HudAction::OpenHudMenu,
    });
    canvas.draw_pill_btn(
        rc_menu,
        "⚙",
        if hover_idx == Some(idx_menu) {
            Rgba::from_u8(51, 65, 85, 0.92)
        } else {
            Rgba::from_u8(20, 28, 42, 0.72)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(186, 230, 253, 1.0),
        TextStyle::Bold,
    );

    // [—] Minimize button
    let idx_hide = new_hits.len();
    let rc_hide = top_row.take(28);
    new_hits.push(HudHitBox {
        rect: rc_hide,
        action: HudAction::ToggleMiniBar,
    });
    canvas.draw_pill_btn(
        rc_hide,
        "—",
        if hover_idx == Some(idx_hide) {
            Rgba::from_u8(51, 65, 85, 0.92)
        } else {
            Rgba::from_u8(20, 28, 42, 0.72)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(148, 163, 184, 1.0),
        TextStyle::Bold,
    );

    // [Todos N ▾] Modular Drawer Toggle Pill (surfaces `· cap M` + amber tint only at >= 80% of cap)
    let td = &state_snap.snapshot.todos;
    let todos_open = drawer.active == ActiveDrawer::Todos;
    let chevron = if todos_open { "▴" } else { "▾" };
    let (todos_lbl, todos_w, todos_near_cap) = format_todos_pill(td.active_count, td.cap, chevron);
    let idx_todos = new_hits.len();
    let rc_todos = top_row.take(todos_w);
    new_hits.push(HudHitBox {
        rect: rc_todos,
        action: HudAction::ToggleTodoDrawer,
    });
    let (todos_bg, todos_border, todos_fg) = if todos_open {
        (
            Rgba::from_u8(23, 54, 90, 0.95),
            if todos_near_cap {
                Rgba::from_u8(245, 158, 11, 0.92)
            } else {
                Rgba::from_u8(56, 189, 248, 0.95)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
        )
    } else if todos_near_cap {
        (
            if hover_idx == Some(idx_todos) {
                Rgba::from_u8(68, 50, 18, 0.94)
            } else {
                Rgba::from_u8(54, 40, 14, 0.90)
            },
            Rgba::from_u8(245, 158, 11, 0.92),
            Rgba::from_u8(253, 230, 138, 1.0),
        )
    } else {
        (
            if hover_idx == Some(idx_todos) {
                Rgba::from_u8(32, 46, 70, 0.90)
            } else {
                Rgba::from_u8(20, 29, 46, 0.78)
            },
            Rgba::from_u8(71, 85, 105, 0.62),
            Rgba::from_u8(203, 213, 225, 1.0),
        )
    };
    canvas.draw_pill_btn(
        rc_todos,
        &todos_lbl,
        todos_bg,
        todos_border,
        todos_fg,
        TextStyle::Bold,
    );

    // Live Parallel Active Chats Status Pill (`3 Active ▾`, clickable vertical drawer)
    let chats_open = drawer.active == ActiveDrawer::ActiveChats;
    let chats_chev = if chats_open { "▴" } else { "▾" };
    let (burn_lbl, burn_bg, burn_border, burn_fg) = match &state_snap.snapshot.token_burn {
        Some(b) => {
            let act = b
                .active_chats_10m
                .max(b.active_carbon_count)
                .max(state_snap.active_chats.len());
            match b.status.as_str() {
                "RED_CARBON_ALARM" => (
                    format!("! {act} Active {chats_chev}"),
                    Rgba::from_u8(88, 22, 28, 0.92),
                    Rgba::from_u8(239, 68, 68, 0.95),
                    Rgba::from_u8(254, 226, 226, 1.0),
                ),
                "YELLOW_CARBON_FULL" => (
                    format!("{act} Active {chats_chev}"),
                    Rgba::from_u8(54, 40, 14, 0.90),
                    Rgba::from_u8(245, 158, 11, 0.92),
                    Rgba::from_u8(253, 230, 138, 1.0),
                ),
                _ => (
                    format!("{act} Active {chats_chev}"),
                    Rgba::from_u8(16, 46, 32, 0.88),
                    Rgba::from_u8(34, 197, 94, 0.85),
                    Rgba::from_u8(187, 247, 208, 1.0),
                ),
            }
        }
        None => (
            format!("… Active {chats_chev}"),
            Rgba::from_u8(20, 28, 42, 0.78),
            Rgba::from_u8(71, 85, 105, 0.55),
            Rgba::from_u8(148, 163, 184, 1.0),
        ),
    };
    let idx_burn = new_hits.len();
    let rc_burn = top_row.take(96);
    new_hits.push(HudHitBox {
        rect: rc_burn,
        action: HudAction::ToggleActiveChatsDrawer,
    });
    canvas.draw_pill_btn(
        rc_burn,
        &burn_lbl,
        if chats_open {
            Rgba::from_u8(23, 54, 90, 0.95)
        } else if hover_idx == Some(idx_burn) {
            Rgba::from_u8(36, 48, 70, 0.92)
        } else {
            burn_bg
        },
        if chats_open {
            Rgba::from_u8(56, 189, 248, 0.95)
        } else {
            burn_border
        },
        if chats_open {
            Rgba::from_u8(224, 242, 254, 1.0)
        } else {
            burn_fg
        },
        TextStyle::Bold,
    );

    // Unread indicator pill (`1 Unread` + vector glow dot) — shown ONLY when >= 1 unarchived top-level chat is unread.
    let unread_n = state_snap.snapshot.unread_count;
    if unread_n > 0 {
        let unread_lbl = format!("   {unread_n} Unread");
        let unread_w = if unread_n >= 100 {
            98
        } else if unread_n >= 10 {
            92
        } else {
            84
        };
        let idx_unread = new_hits.len();
        let rc_unread = top_row.take(unread_w);
        new_hits.push(HudHitBox {
            rect: rc_unread,
            action: HudAction::OpenUnreadChats,
        });
        canvas.draw_pill_btn(
            rc_unread,
            &unread_lbl,
            if hover_idx == Some(idx_unread) {
                Rgba::from_u8(2, 132, 199, 0.96)
            } else if chats_open {
                Rgba::from_u8(3, 105, 161, 0.96)
            } else {
                Rgba::from_u8(14, 74, 126, 0.94)
            },
            Rgba::from_u8(125, 211, 252, 0.96),
            Rgba::from_u8(240, 249, 255, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot(
            (rc_unread.left + 12) as f32,
            (rc_unread.top + rc_unread.bottom) as f32 * 0.5,
            3.1,
            Rgba::from_u8(125, 211, 252, 1.0),
        );
    }

    // Calm neutral monochrome fixed-10m consumption sparkline pill (`10m ▁▂▄▆█ 184k`)
    let burn_10m_open = drawer.active == ActiveDrawer::Burn10m;
    let idx_burn_10m = new_hits.len();
    let rc_burn_10m = top_row.take(BURN_10M_PILL_W);
    new_hits.push(HudHitBox {
        rect: rc_burn_10m,
        action: HudAction::ToggleBurn10mDrawer,
    });
    paint_burn_10m_pill(
        canvas,
        rc_burn_10m,
        state_snap.snapshot.token_burn.as_ref(),
        burn_10m_open,
        hover_idx == Some(idx_burn_10m),
    );

    if !state_snap.snapshot.focus.focus_text.trim().is_empty() {
        let idx_cf = new_hits.len();
        let rc_cf = top_row.take(64);
        new_hits.push(HudHitBox {
            rect: rc_cf,
            action: HudAction::ClearFocus,
        });
        canvas.draw_pill_btn(
            rc_cf,
            "× Focus",
            if hover_idx == Some(idx_cf) {
                Rgba::from_u8(62, 34, 46, 0.92)
            } else {
                Rgba::from_u8(20, 28, 42, 0.72)
            },
            if hover_idx == Some(idx_cf) {
                Rgba::from_u8(244, 63, 94, 0.75)
            } else {
                Rgba::from_u8(71, 85, 105, 0.55)
            },
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );
    }

    // Left fixed AgyCockpit title / status label fills all remaining space cleanly
    let (left_dot_col, left_label) = format_hud_bar_title(
        state_snap,
        top_ask,
        crate::sse_client::current_server_port(),
    );

    let left_fg = if !state_snap.last_feedback.is_empty() {
        Rgba::from_u8(74, 222, 128, 1.0)
    } else if !state_snap.connected {
        Rgba::from_u8(251, 191, 36, 1.0)
    } else {
        Rgba::from_u8(241, 245, 249, 0.98)
    };
    let left_max_x = top_row.remaining_right() - 4;
    let text_left = if let Some(dot_c) = left_dot_col {
        canvas.draw_glow_dot((ox + 26) as f32, (oy + 17) as f32, 3.8, dot_c);
        ox + 37
    } else {
        ox + 22
    };
    canvas.draw_text(
        RECT {
            left: text_left,
            top: oy,
            right: left_max_x,
            bottom: oy + COLLAPSED_HEIGHT,
        },
        &left_label,
        TextStyle::Bold,
        left_fg,
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    let mut drawer_top = oy + COLLAPSED_HEIGHT;
    if let Some(ask) = top_ask {
        let card_h = compute_ask_card_height(ask, ask_ui);
        paint_ask_card(
            canvas,
            ox,
            w,
            drawer_top,
            card_h,
            ask,
            state_snap.snapshot.asks.len(),
            ask_ui,
            hover_idx,
            &mut new_hits,
        );
        drawer_top += card_h;
    }

    match drawer.active {
        ActiveDrawer::Todos => {
            paint_todo_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                &state_snap.snapshot.todos,
                drawer,
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::ActiveChats => {
            paint_active_chats_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                &state_snap.active_chats,
                &state_snap.unread_chats,
                state_snap.snapshot.unread_count,
                state_snap.snapshot.token_burn.as_ref(),
                &state_snap.snapshot.focus.main_project_id,
                &state_snap.snapshot.focus.main_project_name,
                drawer.active_chats_scroll,
                drawer.active_window_dropdown_open,
                selected_active_chat,
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::Burn10m => {
            paint_burn_10m_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                state_snap.snapshot.token_burn.as_ref(),
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::None => {}
    }

    new_hits
}

/// Formats the Monitor-2 HUD left title anchored on `"AgyCockpit"`.
/// Never falls back silently to an unlabeled `#1` `TODOS.md` item.
fn format_hud_bar_title(
    state_snap: &HudRuntimeState,
    top_ask: Option<&HudAskDto>,
    port: u16,
) -> (Option<Rgba>, String) {
    if !state_snap.last_feedback.is_empty() {
        return (None, state_snap.last_feedback.clone());
    }
    if !state_snap.connected {
        return (
            Some(Rgba::from_u8(251, 191, 36, 1.0)),
            format!("AgyCockpit  •  Connecting :{port}…"),
        );
    }
    if let Some(a) = top_ask {
        if a.is_system_hygiene() {
            let cnt = a.triage_items.len();
            let label = if cnt > 0 {
                format!("AgyCockpit  •  Sidebar Hygiene ({cnt} idle ready)")
            } else {
                "AgyCockpit  •  Sidebar Hygiene ready".to_string()
            };
            return (Some(Rgba::from_u8(20, 184, 166, 1.0)), label);
        }
        if a.is_live_ask() {
            return (
                Some(Rgba::from_colorref(
                    parse_hex_color(&a.spine_hex, rgb(56, 189, 248)),
                    1.0,
                )),
                format!(
                    "AgyCockpit  •  ⚡ {} waiting on Option A / B ({} queued)",
                    a.project,
                    state_snap.snapshot.asks.len()
                ),
            );
        }
        return (
            Some(Rgba::from_u8(245, 158, 11, 1.0)),
            format!(
                "AgyCockpit  •  {} parked ask ({} queued)",
                a.project,
                state_snap.snapshot.asks.len()
            ),
        );
    }
    let focus_txt = state_snap.snapshot.focus.focus_text.trim();
    if !focus_txt.is_empty() {
        return (
            Some(Rgba::from_u8(56, 189, 248, 1.0)),
            format!(
                "AgyCockpit  •  🎯 {focus_txt} ({}m)",
                state_snap.snapshot.focus.focus_elapsed_mins
            ),
        );
    }
    let main_proj = state_snap.snapshot.focus.main_project_name.trim();
    if !main_proj.is_empty() {
        return (
            Some(Rgba::from_u8(56, 189, 248, 1.0)),
            format!("AgyCockpit  •  {main_proj}"),
        );
    }
    (Some(Rgba::from_u8(56, 189, 248, 1.0)), "AgyCockpit".to_string())
}

/// Formats the Monitor-2 HUD Todos pill label, pill width, and near-cap warning flag.
/// Keeps the pill compact (`"Todos 10 ▾"`) below 80% of the anti-backlog cap,
/// and surfaces the cap once `active_count` reaches `>= 80%` (e.g. `>= 16` for cap `20`).
fn format_todos_pill(active_count: usize, cap: usize, chevron: &str) -> (String, i32, bool) {
    let eff_cap = if cap == 0 { 20 } else { cap };
    let near_cap = active_count.saturating_mul(5) >= eff_cap.saturating_mul(4);
    if near_cap {
        (
            format!("Todos {active_count} · cap {eff_cap} {chevron}"),
            142,
            true,
        )
    } else {
        (format!("Todos {active_count} {chevron}"), 94, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse_client::HudTriageItemDto;

    #[test]
    fn todos_pill_surfaces_cap_only_near_limit() {
        assert_eq!(
            format_todos_pill(10, 20, "▾"),
            ("Todos 10 ▾".to_string(), 94, false)
        );
        assert_eq!(
            format_todos_pill(15, 20, "▴"),
            ("Todos 15 ▴".to_string(), 94, false)
        );
        assert_eq!(
            format_todos_pill(16, 20, "▾"),
            ("Todos 16 · cap 20 ▾".to_string(), 142, true)
        );
        assert_eq!(
            format_todos_pill(20, 0, "▾"),
            ("Todos 20 · cap 20 ▾".to_string(), 142, true)
        );
        assert_eq!(
            format_todos_pill(8, 10, "▾"),
            ("Todos 8 · cap 10 ▾".to_string(), 142, true)
        );
    }

    #[test]
    fn peek_and_expanded_heights_scale_for_hygiene_and_live_asks() {
        let mut ask = HudAskDto {
            ask_id: "sys-close-triage".to_string(),
            card_kind: "system_hygiene".to_string(),
            question: "Close 3 idle threads?".to_string(),
            triage_items: vec![
                HudTriageItemDto {
                    id: "c1".to_string(),
                    project_name: "VectorCore".to_string(),
                    spine_hex: "#a855f7".to_string(),
                    status_code: "CHAT".to_string(),
                    topic: "Check logs".to_string(),
                    age_label: "2h".to_string(),
                },
                HudTriageItemDto {
                    id: "c2".to_string(),
                    project_name: "SpecGraph".to_string(),
                    spine_hex: "#22c55e".to_string(),
                    status_code: "DONE".to_string(),
                    topic: "Old bug".to_string(),
                    age_label: "6h".to_string(),
                },
            ],
            ..Default::default()
        };
        let mut ui = AskCardUiState::default();
        assert_eq!(compute_ask_card_height(&ask, &ui), PEEK_ASK_CARD_H);
        ui.expanded = true;
        assert_eq!(compute_ask_card_height(&ask, &ui), 116 + 2 * TRIAGE_ROW_H);

        ask.card_kind = "live_ask".to_string();
        ask.details = "Line 1\nLine 2\nLine 3".to_string();
        assert!(compute_ask_card_height(&ask, &ui) > PEEK_ASK_CARD_H);
    }

    #[test]
    fn ask_and_hygiene_buttons_fit_proportionally_on_narrow_and_full_widths() {
        for w in [580, 620, 940] {
            let (ha, hb) = compute_hygiene_btn_rects(0, w, 10, 48);
            assert!(ha.left >= 14 && ha.right < hb.left && hb.right == w - 14);
            let (pa, pb, pp) = compute_peek_ask_btn_rects(0, w, 10, 56);
            assert!(pa.left >= 14 && pa.right < pb.left && pb.right < pp.left && pp.right == w - 14);
        }
        let (pa, pb, pp) = compute_peek_ask_btn_rects(0, 940, 10, 56);
        assert_eq!((pa.right, pb.left, pb.right, pp.left), (420, 430, 836, 844));
    }

    #[test]
    fn bar_title_stays_fixed_on_agycockpit_and_ignores_top_todo() {
        use crate::sse_client::HudTodoItemDto;

        let mut st = HudRuntimeState {
            connected: true,
            ..HudRuntimeState::default()
        };
        st.snapshot.todos.top_focus.push(HudTodoItemDto {
            id: "t1".to_string(),
            text: "Secret unlabeled todo".to_string(),
            ..Default::default()
        });
        assert_eq!(format_hud_bar_title(&st, None, 4320).1, "AgyCockpit");

        st.snapshot.focus.main_project_name = "VectorCore".to_string();
        assert_eq!(format_hud_bar_title(&st, None, 4320).1, "AgyCockpit  •  VectorCore");

        st.snapshot.focus.focus_text = "Fix layout".to_string();
        st.snapshot.focus.focus_elapsed_mins = 12;
        assert_eq!(format_hud_bar_title(&st, None, 4320).1, "AgyCockpit  •  🎯 Fix layout (12m)");

        let live_ask = HudAskDto {
            ask_id: "ask-1".to_string(),
            card_kind: "live_ask".to_string(),
            status: "pending".to_string(),
            project: "SpecGraph".to_string(),
            ..Default::default()
        };
        st.snapshot.asks.push(live_ask.clone());
        assert_eq!(
            format_hud_bar_title(&st, Some(&live_ask), 4320).1,
            "AgyCockpit  •  ⚡ SpecGraph waiting on Option A / B (1 queued)"
        );
    }
}
