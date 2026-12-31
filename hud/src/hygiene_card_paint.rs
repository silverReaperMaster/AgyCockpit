//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/hygiene_card_paint.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable `system_hygiene` Sidebar Close-Triage HUD card painter (collapsed 3-chip peek strip, expanded per-thread checkbox selector, 1-chat-floor-safe batch close, and 4h snooze).
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    crate::ask_card_paint, crate::canvas, crate::hud_actions, crate::layout, crate::state_types
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Disable the primary Close button when the user unchecks all threads so empty close-triage mutations never fire, and preserve non-overlapping `63% / 37%` action button splits across narrow and wide monitors.
//!    - Never:     Never call OS APIs directly or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `compute_hygiene_btn_rects` and `paint_hygiene_triage_card`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use crate::ask_card_paint::{AskCardUiState, MAX_VISIBLE_TRIAGE_ROWS, TRIAGE_ROW_H};
use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::hud_actions::{HudAction, HudHitBox};
use crate::layout::FlexRowRight;
use crate::state_types::HudAskDto;

pub fn compute_hygiene_btn_rects(ox: i32, w: i32, top: i32, bottom: i32) -> (Rect, Rect) {
    let inner_w = (w - 28).max(200);
    let a_w = ((inner_w - 10) * 63) / 100;
    let rc_a = Rect {
        left: ox + 14,
        top,
        right: ox + 14 + a_w,
        bottom,
    };
    let rc_b = Rect {
        left: rc_a.right + 10,
        top,
        right: ox + w - 14,
        bottom,
    };
    (rc_a, rc_b)
}

#[allow(clippy::too_many_arguments)]
pub fn paint_hygiene_triage_card(
    canvas: &dyn HudPainter,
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
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + w - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.16),
        1.0,
    );

    let hdr_y1 = y_top + 6;
    let hdr_y2 = y_top + 25;

    let mut hrow = FlexRowRight::new(ox + w - 12, hdr_y1 - 1, hdr_y2 + 1, 8);
    let idx_exp = hits.len();
    let exp_lbl = if ask_ui.expanded {
        "▴ Collapse"
    } else {
        "▾ Expand"
    };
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

    let mut cur_x = ox + 14;
    let badge_rc = Rect {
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
        Rect {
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

    let body_top = y_top + 28;
    let btn_bottom = y_top + card_h - 10;

    canvas.draw_text(
        Rect {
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

    let fallback_sky = Rgba::from_u8(56, 189, 248, 1.0);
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
            let row_rc = Rect {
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

            let chk_rc = Rect {
                left: ox + 22,
                top: ry1 + 4,
                right: ox + 38,
                bottom: ry1 + 20,
            };
            canvas.draw_checkbox(chk_rc, checked, false, hovered);

            let dot_col = Rgba::from_hex(&item.spine_hex, fallback_sky, 0.98);
            canvas.draw_glow_dot((ox + 50) as f32, (ry1 + ry2) as f32 * 0.5, 3.5, dot_col);

            canvas.draw_text(
                Rect {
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
                Rect {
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
                Rect {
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
                Rect {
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
            let chip_w = ((avail_w - (show_n as i32 - 1) * 8) / show_n as i32).clamp(160, 290);

            for item in ask.triage_items.iter().take(show_n) {
                let c_rc = Rect {
                    left: cx,
                    top: chip_y1,
                    right: (cx + chip_w).min(ox + w - 14 - more_reserve),
                    bottom: chip_y2,
                };
                canvas.fill_rounded_rect(c_rc, 6.0, Rgba::from_u8(20, 29, 46, 0.80));
                canvas.stroke_rounded_rect(c_rc, 6.0, Rgba::from_u8(56, 74, 102, 0.55), 1.0);

                let dot_col = Rgba::from_hex(&item.spine_hex, fallback_sky, 0.98);
                canvas.draw_glow_dot(
                    (c_rc.left + 10) as f32,
                    (chip_y1 + chip_y2) as f32 * 0.5,
                    3.3,
                    dot_col,
                );

                let chip_txt =
                    format!("{} ({} {})", item.topic, item.status_code, item.age_label);
                canvas.draw_text(
                    Rect {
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
                let m_rc = Rect {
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
                Rect {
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
            rect: Rect {
                left: ox + 14,
                top: body_top,
                right: ox + w - 14,
                bottom: btn_top - 1,
            },
            action: HudAction::ToggleAskExpand,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_types::HudTriageItemDto;

    struct RecordingPainter;

    impl HudPainter for RecordingPainter {
        fn fill_rect(&self, _rc: Rect, _color: Rgba) {}
        fn fill_rounded_rect(&self, _rc: Rect, _radius: f32, _color: Rgba) {}
        fn stroke_rounded_rect(&self, _rc: Rect, _radius: f32, _color: Rgba, _stroke_w: f32) {}
        fn fill_ellipse(&self, _cx: f32, _cy: f32, _rx: f32, _ry: f32, _color: Rgba) {}
        fn draw_line(&self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _color: Rgba, _width: f32) {}
        fn draw_text(
            &self,
            _rc: Rect,
            _text: &str,
            _style: TextStyle,
            _color: Rgba,
            _align: TextAlign,
            _valign: TextVAlign,
            _wrap: bool,
            _ellipsis: bool,
        ) {
        }
    }

    fn sample_triage_ask() -> HudAskDto {
        HudAskDto {
            ask_id: "sys-close-triage".to_string(),
            project: "System".to_string(),
            question: "Close & archive 2 idle threads?".to_string(),
            option_a: "Close All 2 & Archive".to_string(),
            option_b: "Snooze 4 Hours".to_string(),
            recommendation: "A".to_string(),
            triage_items: vec![
                HudTriageItemDto {
                    id: "c1".to_string(),
                    project_name: "AgyCockpit".to_string(),
                    spine_hex: "#38bdf8".to_string(),
                    status_code: "CHAT".to_string(),
                    topic: "Old Chat 1".to_string(),
                    age_label: "2d ago".to_string(),
                },
                HudTriageItemDto {
                    id: "c2".to_string(),
                    project_name: "Myrmekia".to_string(),
                    spine_hex: "#f97316".to_string(),
                    status_code: "DONE".to_string(),
                    topic: "Old Done 2".to_string(),
                    age_label: "1d ago".to_string(),
                },
            ],
            ..HudAskDto::default()
        }
    }

    #[test]
    fn hygiene_buttons_split_cleanly_across_monitor_widths() {
        for w in [580, 620, 940] {
            let (ha, hb) = compute_hygiene_btn_rects(0, w, 10, 48);
            assert!(ha.left >= 14 && ha.right < hb.left && hb.right == w - 14);
        }
    }

    #[test]
    fn collapsed_hygiene_card_expand_hitbox_covers_chips_without_overlapping_buttons() {
        let painter = RecordingPainter;
        let ask = sample_triage_ask();
        let ask_ui = AskCardUiState::default();
        let mut hits = Vec::new();
        paint_hygiene_triage_card(&painter, 0, 940, 50, 132, &ask, 1, &ask_ui, None, &mut hits);

        let expand_hits: Vec<_> = hits
            .iter()
            .filter(|h| h.action == HudAction::ToggleAskExpand)
            .collect();
        assert!(
            !expand_hits.is_empty(),
            "collapsed card must emit ToggleAskExpand hitbox"
        );
        let btn_a = hits
            .iter()
            .find(|h| matches!(h.action, HudAction::ResolveAsk(_, "a", true)))
            .expect("collapsed card must emit Option A hitbox");
        let btn_b = hits
            .iter()
            .find(|h| matches!(h.action, HudAction::ResolveAsk(_, "b", true)))
            .expect("collapsed card must emit Option B hitbox");

        // Chips render down to y_top + 77 (127); clicking at y_top + 76 (126) must hit ToggleAskExpand without overlapping buttons.
        assert!(
            expand_hits
                .iter()
                .any(|h| h.rect.contains(40, 50 + 76) && h.rect.bottom < btn_a.rect.top && h.rect.bottom < btn_b.rect.top)
        );
    }

    #[test]
    fn expanded_hygiene_card_checkboxes_switch_primary_action_and_disable_when_empty() {
        let painter = RecordingPainter;
        let ask = sample_triage_ask();

        // Uncheck c1 -> primary button becomes CloseSelectedTriage(["c2"])
        let mut ask_ui = AskCardUiState {
            expanded: true,
            ..AskCardUiState::default()
        };
        ask_ui.unchecked_triage.insert("c1".to_string());
        let mut hits = Vec::new();
        paint_hygiene_triage_card(&painter, 0, 940, 50, 260, &ask, 1, &ask_ui, None, &mut hits);
        assert!(
            hits.iter()
                .any(|h| h.action == HudAction::ToggleTriageItem("c1".to_string()))
        );
        assert!(
            hits.iter()
                .any(|h| h.action == HudAction::CloseSelectedTriage(vec!["c2".to_string()]))
        );

        // Uncheck both -> primary button disabled (no Option A or CloseSelectedTriage hitbox)
        ask_ui.unchecked_triage.insert("c2".to_string());
        hits.clear();
        paint_hygiene_triage_card(&painter, 0, 940, 50, 260, &ask, 1, &ask_ui, None, &mut hits);
        assert!(
            !hits
                .iter()
                .any(|h| matches!(h.action, HudAction::ResolveAsk(_, "a", true) | HudAction::CloseSelectedTriage(_)))
        );
        assert!(
            hits.iter()
                .any(|h| matches!(h.action, HudAction::ResolveAsk(_, "b", true)))
        );
    }
}
