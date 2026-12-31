//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/ask_card_paint.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable `ask_architect` Live & Parked Option A/B decision card word-wrap layout estimator (`estimate_wrapped_lines`, `layout_live_ask_card`) and vector painter (`paint_live_or_parked_ask_card`).
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::collections::HashSet, crate::canvas, crate::hud_actions, crate::layout, crate::state_types
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Wrap full Option A/B questions and choices cleanly across narrow and wide monitors without single-line truncation, and expose symmetrical Option A / Option B `HudHitBox` targets.
//!    - Never:     Never call OS APIs directly or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `AskCardUiState`, `LiveAskLayout`, `estimate_wrapped_lines`, `strip_chat_title_decorations`, `compute_ask_card_height`, and `paint_live_or_parked_ask_card`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::collections::HashSet;

use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::hud_actions::{HudAction, HudHitBox};
use crate::layout::FlexRowRight;
use crate::state_types::{HudAskDto, HudRuntimeState};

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

pub fn collect_ask_detail_bullets(ask: &HudAskDto) -> Vec<String> {
    let normalized = ask
        .details
        .replace("\\r\\n", "\n")
        .replace("\\n", "\n")
        .replace("\r\n", "\n");
    let mut lines = Vec::new();
    for raw in normalized.lines() {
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

/// Conservative pure-Rust word-wrap line estimator calibrated to proportional UI metrics
/// (`char_px_tenths`: `80` = 8.0 DIP/char for `Title`, `72` = 7.2 DIP/char for `Bold`,
/// `68` = 6.8 DIP/char for `Small`) so wrapped text blocks never run short vertically.
pub fn estimate_wrapped_lines(
    text: &str,
    avail_px: i32,
    char_px_tenths: i32,
    max_lines: usize,
) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let cap_tenths = (avail_px.max(120) * 10).max(char_px_tenths);
    let mut total_lines = 0usize;

    for para in trimmed.lines() {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let mut line_used = 0i32;
        let mut para_lines = 1usize;

        for word in p.split_whitespace() {
            let word_w = (word.chars().count() as i32).max(1) * char_px_tenths;
            let space_w = if line_used > 0 { char_px_tenths } else { 0 };

            if line_used > 0 && line_used + space_w + word_w > cap_tenths {
                para_lines += 1;
                line_used = 0;
            }

            if word_w > cap_tenths {
                let extra = ((word_w - 1) / cap_tenths) as usize;
                para_lines += extra;
                line_used = word_w % cap_tenths;
                if line_used == 0 {
                    line_used = cap_tenths;
                }
            } else if line_used == 0 {
                line_used = word_w;
            } else {
                line_used += char_px_tenths + word_w;
            }
        }
        total_lines += para_lines;
        if total_lines >= max_lines {
            return max_lines.max(1);
        }
    }

    total_lines.clamp(1, max_lines.max(1))
}

fn format_recommendation_line(ask: &HudAskDto) -> Option<(Option<&'static str>, String)> {
    let rec_choice = ask.recommended_choice();
    let why = ask.recommendation_why()?;
    let line = match rec_choice {
        Some("a") => format!("★ Why A: {why}"),
        Some("b") => format!("★ Why B: {why}"),
        _ => format!("★ Rec: {why}"),
    };
    Some((rec_choice, line))
}

const fn option_btn_height_for_lines(lines: usize) -> i32 {
    match lines {
        0 | 1 => 34,
        2 => 48,
        3 => 62,
        _ => 76,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LiveAskLayout {
    pub question_h: i32,
    pub rec_line: Option<(Option<&'static str>, String)>,
    pub rec_h: i32,
    pub ctx_text: String,
    pub ctx_h: i32,
    pub detail_bullets: Vec<String>,
    pub bullet_heights: Vec<i32>,
    pub details_box_h: i32,
    pub btn_a_h: i32,
    pub btn_b_h: i32,
    pub total_h: i32,
}

pub(crate) fn layout_live_ask_card(ask: &HudAskDto, expanded: bool, bar_w: i32) -> LiveAskLayout {
    let eff_w = bar_w.max(420);
    let text_w = (eff_w - 36).max(200);

    let q_lines = estimate_wrapped_lines(&ask.question, text_w, 80, 4);
    let question_h = (q_lines as i32) * 19 + 2;

    let rec_line = format_recommendation_line(ask);
    let rec_h = match &rec_line {
        Some((_, txt)) => {
            let lines = estimate_wrapped_lines(txt, text_w, 68, 2);
            (lines as i32) * 17 + 2
        }
        None => 0,
    };

    let ctx_text = ask.context_line.trim().to_string();
    let ctx_h = if ctx_text.is_empty() {
        0
    } else {
        let lines = estimate_wrapped_lines(&ctx_text, text_w, 68, 2);
        (lines as i32) * 16 + 2
    };

    let detail_bullets = collect_ask_detail_bullets(ask);
    let mut bullet_heights = Vec::new();
    let details_box_h = if expanded && !detail_bullets.is_empty() {
        let bullet_w = (eff_w - 54).max(180);
        let mut sum = 10;
        for (idx, b) in detail_bullets.iter().enumerate() {
            let bl = estimate_wrapped_lines(b, bullet_w, 68, 4);
            let bh = (bl as i32) * 17 + 2;
            bullet_heights.push(bh);
            sum += bh;
            if idx + 1 < detail_bullets.len() {
                sum += 3;
            }
        }
        sum
    } else {
        0
    };

    let rec = ask.recommended_choice();
    let btn_w = (eff_w - 32).max(220);
    let a_badge_reserve = if rec == Some("a") { 68 } else { 54 };
    let b_badge_reserve = if rec == Some("b") { 68 } else { 54 };
    let a_lines = estimate_wrapped_lines(&ask.option_a, btn_w - a_badge_reserve, 72, 4);
    let b_lines = estimate_wrapped_lines(&ask.option_b, btn_w - b_badge_reserve, 72, 4);
    let btn_a_h = option_btn_height_for_lines(a_lines);
    let btn_b_h = option_btn_height_for_lines(b_lines);

    let mut y = 4 + 6 + 22 + 5 + question_h;
    if rec_h > 0 {
        y += 3 + rec_h;
    }
    if ctx_h > 0 {
        y += 2 + ctx_h;
    }
    if details_box_h > 0 {
        y += 5 + details_box_h;
    }
    y += 7 + btn_a_h + 6 + btn_b_h + 8 + 6;

    LiveAskLayout {
        question_h,
        rec_line,
        rec_h,
        ctx_text,
        ctx_h,
        detail_bullets,
        bullet_heights,
        details_box_h,
        btn_a_h,
        btn_b_h,
        total_h: y,
    }
}

pub fn strip_chat_title_decorations(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("[C]") {
        s = rest.trim_start();
    }
    loop {
        let mut chars = s.chars();
        let Some(first) = chars.next() else {
            break;
        };
        if matches!(
            first,
            '🔵' | '🟠' | '🔴' | '🟢' | '🟣' | '🟡' | '🟤' | '⚪' | '⚫' | '🩵' | '🩷' | '🩶' | '📌'
        ) {
            s = chars.as_str().trim_start();
            continue;
        }
        if first == '\u{fe0f}' {
            s = chars.as_str().trim_start();
            continue;
        }
        break;
    }
    if let Some(bracket_end) = s.find(']')
        && bracket_end <= 16
        && s[..bracket_end].contains('[')
    {
        s = s[bracket_end + 1..].trim_start();
    }
    s.trim().to_string()
}

pub fn resolve_ask_chat_topic(state_snap: &HudRuntimeState, ask: &HudAskDto) -> Option<String> {
    let cid = ask.conversation_id.trim();
    if cid.is_empty() {
        return None;
    }
    let raw_lbl = state_snap
        .active_chats
        .iter()
        .find(|c| c.conversation_id == cid)
        .map(|c| c.label.as_str())
        .or_else(|| {
            state_snap
                .unread_chats
                .iter()
                .find(|u| u.conversation_id == cid)
                .map(|u| u.label.as_str())
        })?;
    let clean = strip_chat_title_decorations(raw_lbl);
    if clean.is_empty() { None } else { Some(clean) }
}

pub fn compute_ask_card_height(ask: &HudAskDto, ask_ui: &AskCardUiState, bar_w: i32) -> i32 {
    if ask.is_system_hygiene() {
        if !ask_ui.expanded {
            return PEEK_ASK_CARD_H;
        }
        let vis_rows = ask.triage_items.len().clamp(1, MAX_VISIBLE_TRIAGE_ROWS) as i32;
        return 116 + vis_rows * TRIAGE_ROW_H;
    }
    layout_live_ask_card(ask, ask_ui.expanded, bar_w).total_h
}

#[allow(clippy::too_many_arguments)]
pub fn paint_live_or_parked_ask_card(
    canvas: &dyn HudPainter,
    ox: i32,
    w: i32,
    y_top: i32,
    card_h: i32,
    ask: &HudAskDto,
    chat_topic: Option<&str>,
    total_asks: usize,
    ask_ui: &AskCardUiState,
    hover_idx: Option<usize>,
    hits: &mut Vec<HudHitBox>,
) {
    let is_live = ask.is_live_ask();
    let rec = ask.recommended_choice();
    let spine_col = Rgba::from_hex(&ask.spine_hex, Rgba::from_u8(56, 189, 248, 1.0), 0.98);
    let layout = layout_live_ask_card(ask, ask_ui.expanded, w);

    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + w - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.18),
        1.0,
    );

    let panel_rc = Rect {
        left: ox + 8,
        top: y_top + 4,
        right: ox + w - 8,
        bottom: y_top + card_h - 6,
    };
    canvas.fill_rounded_rect(panel_rc, 8.5, Rgba::from_u8(15, 23, 38, 0.96));
    canvas.stroke_rounded_rect(
        panel_rc,
        8.5,
        if is_live {
            Rgba::from_u8(56, 189, 248, 0.32)
        } else {
            Rgba::from_u8(245, 158, 11, 0.30)
        },
        1.0,
    );

    let hdr_y1 = panel_rc.top + 6;
    let hdr_y2 = hdr_y1 + 22;
    let hdr_cy = (hdr_y1 + hdr_y2) as f32 * 0.5;

    let mut hrow = FlexRowRight::new(ox + w - 16, hdr_y1, hdr_y2, 6);

    let detail_count = layout.detail_bullets.len();
    if detail_count > 0 {
        let idx_exp = hits.len();
        let (exp_lbl, exp_w) = if ask_ui.expanded {
            ("▴ Hide".to_string(), 68)
        } else {
            (format!("▾ Details ({detail_count})"), 96)
        };
        let rc_exp = hrow.take(exp_w);
        hits.push(HudHitBox {
            rect: rc_exp,
            action: HudAction::ToggleAskExpand,
        });
        canvas.draw_pill_btn(
            rc_exp,
            &exp_lbl,
            if hover_idx == Some(idx_exp) {
                Rgba::from_u8(34, 50, 78, 0.95)
            } else {
                Rgba::from_u8(22, 32, 50, 0.88)
            },
            Rgba::from_u8(71, 85, 105, 0.72),
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );
    }

    let idx_p = hits.len();
    let (p_lbl, p_choice, p_w) = if is_live {
        ("Park", "park", 56)
    } else {
        ("Dismiss", "dismiss", 68)
    };
    let rc_p = hrow.take(p_w);
    hits.push(HudHitBox {
        rect: rc_p,
        action: HudAction::ResolveAsk(ask.ask_id.clone(), p_choice, false),
    });
    canvas.draw_pill_btn(
        rc_p,
        p_lbl,
        if hover_idx == Some(idx_p) {
            Rgba::from_u8(51, 65, 85, 0.95)
        } else {
            Rgba::from_u8(22, 32, 50, 0.88)
        },
        Rgba::from_u8(71, 85, 105, 0.72),
        Rgba::from_u8(203, 213, 225, 1.0),
        TextStyle::Small,
    );

    if total_asks > 1 {
        let q_badge = format!("1 / {total_asks}");
        let q_rc = hrow.take(44);
        canvas.draw_badge_pill(
            q_rc,
            &q_badge,
            Rgba::from_u8(20, 30, 48, 0.90),
            Rgba::from_u8(71, 85, 105, 0.65),
            Rgba::from_u8(148, 163, 184, 1.0),
            TextStyle::Small,
        );
    }
    let hdr_right = hrow.remaining_right() - 4;

    let mut cur_x = ox + 16;
    if is_live {
        let badge_rc = Rect {
            left: cur_x,
            top: hdr_y1 + 1,
            right: cur_x + 58,
            bottom: hdr_y2 - 1,
        };
        canvas.draw_badge_pill(
            badge_rc,
            "  LIVE",
            Rgba::from_u8(14, 46, 74, 0.95),
            Rgba::from_u8(56, 189, 248, 0.95),
            Rgba::from_u8(125, 211, 252, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot(
            (cur_x + 10) as f32,
            hdr_cy,
            2.9,
            Rgba::from_u8(56, 189, 248, 1.0),
        );
        cur_x = badge_rc.right + 11;
    } else {
        let badge_rc = Rect {
            left: cur_x,
            top: hdr_y1 + 1,
            right: cur_x + 76,
            bottom: hdr_y2 - 1,
        };
        canvas.draw_badge_pill(
            badge_rc,
            "  PARKED",
            Rgba::from_u8(52, 36, 12, 0.95),
            Rgba::from_u8(245, 158, 11, 0.95),
            Rgba::from_u8(253, 230, 138, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_pause_icon(cur_x + 8, hdr_y1 + 6, Rgba::from_u8(253, 230, 138, 1.0));
        cur_x = badge_rc.right + 11;
    }

    canvas.draw_glow_dot(cur_x as f32, hdr_cy, 3.6, spine_col);
    cur_x += 10;

    let hdr_txt = match chat_topic {
        Some(topic) if !topic.is_empty() => format!("{}  ·  {topic}", ask.project),
        _ => ask.project.clone(),
    };
    canvas.draw_text(
        Rect {
            left: cur_x,
            top: hdr_y1,
            right: hdr_right.max(cur_x + 40),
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

    let mut cur_y = hdr_y2 + 5;
    let body_hit_top = cur_y;
    canvas.draw_text(
        Rect {
            left: ox + 18,
            top: cur_y,
            right: ox + w - 18,
            bottom: cur_y + layout.question_h,
        },
        &ask.question,
        TextStyle::Title,
        Rgba::from_u8(248, 250, 252, 1.0),
        TextAlign::Left,
        TextVAlign::Top,
        true,
        true,
    );
    cur_y += layout.question_h;

    if let Some((rec_side, rec_txt)) = &layout.rec_line {
        cur_y += 3;
        let rec_fg = match *rec_side {
            Some("a") => Rgba::from_u8(125, 211, 252, 0.96),
            Some("b") => Rgba::from_u8(216, 180, 254, 0.96),
            _ => Rgba::from_u8(253, 230, 138, 0.96),
        };
        canvas.draw_text(
            Rect {
                left: ox + 18,
                top: cur_y,
                right: ox + w - 18,
                bottom: cur_y + layout.rec_h,
            },
            rec_txt,
            TextStyle::Small,
            rec_fg,
            TextAlign::Left,
            TextVAlign::Top,
            true,
            true,
        );
        cur_y += layout.rec_h;
    }

    if layout.ctx_h > 0 {
        cur_y += 2;
        canvas.draw_text(
            Rect {
                left: ox + 18,
                top: cur_y,
                right: ox + w - 18,
                bottom: cur_y + layout.ctx_h,
            },
            &layout.ctx_text,
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.90),
            TextAlign::Left,
            TextVAlign::Top,
            true,
            true,
        );
        cur_y += layout.ctx_h;
    }

    if layout.details_box_h > 0 {
        cur_y += 5;
        let box_rc = Rect {
            left: ox + 16,
            top: cur_y,
            right: ox + w - 16,
            bottom: cur_y + layout.details_box_h,
        };
        canvas.fill_rounded_rect(box_rc, 6.0, Rgba::from_u8(9, 14, 24, 0.82));
        canvas.fill_rounded_rect(
            Rect {
                left: box_rc.left + 2,
                top: box_rc.top + 4,
                right: box_rc.left + 5,
                bottom: box_rc.bottom - 4,
            },
            1.5,
            spine_col,
        );
        let mut by = box_rc.top + 5;
        for (bullet, &bh) in layout
            .detail_bullets
            .iter()
            .zip(layout.bullet_heights.iter())
        {
            canvas.draw_text(
                Rect {
                    left: box_rc.left + 13,
                    top: by,
                    right: box_rc.right - 8,
                    bottom: by + bh,
                },
                bullet,
                TextStyle::Small,
                Rgba::from_u8(203, 213, 225, 0.95),
                TextAlign::Left,
                TextVAlign::Top,
                true,
                true,
            );
            by += bh + 3;
        }
        cur_y += layout.details_box_h;
    }

    let body_hit_bottom = cur_y;
    if detail_count > 0 && body_hit_bottom > body_hit_top + 6 {
        hits.push(HudHitBox {
            rect: Rect {
                left: ox + 16,
                top: body_hit_top,
                right: ox + w - 16,
                bottom: body_hit_bottom,
            },
            action: HudAction::ToggleAskExpand,
        });
    }

    let row_a_top = cur_y + 7;
    let rc_a = Rect {
        left: ox + 16,
        top: row_a_top,
        right: ox + w - 16,
        bottom: row_a_top + layout.btn_a_h,
    };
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
                "A ★",
                Rgba::from_u8(12, 74, 110, 0.98),
                Rgba::from_u8(125, 211, 252, 1.0),
            )
        } else {
            (
                "A",
                Rgba::from_u8(18, 42, 68, 0.95),
                Rgba::from_u8(125, 211, 252, 0.95),
            )
        }),
        &ask.option_a,
        if hover_idx == Some(idx_a) {
            Rgba::from_u8(22, 68, 108, 0.98)
        } else if a_rec {
            Rgba::from_u8(16, 48, 78, 0.96)
        } else {
            Rgba::from_u8(15, 34, 56, 0.93)
        },
        if a_rec {
            Rgba::from_u8(56, 189, 248, 0.98)
        } else {
            Rgba::from_u8(56, 128, 176, 0.65)
        },
        Rgba::from_u8(240, 249, 255, 1.0),
        TextStyle::Bold,
        TextStyle::Bold,
    );

    let row_b_top = rc_a.bottom + 6;
    let rc_b = Rect {
        left: ox + 16,
        top: row_b_top,
        right: ox + w - 16,
        bottom: row_b_top + layout.btn_b_h,
    };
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
                "B ★",
                Rgba::from_u8(82, 36, 128, 0.98),
                Rgba::from_u8(233, 213, 255, 1.0),
            )
        } else {
            (
                "B",
                Rgba::from_u8(44, 26, 74, 0.95),
                Rgba::from_u8(216, 180, 254, 0.95),
            )
        }),
        &ask.option_b,
        if hover_idx == Some(idx_b) {
            Rgba::from_u8(64, 36, 102, 0.98)
        } else if b_rec {
            Rgba::from_u8(46, 26, 78, 0.96)
        } else {
            Rgba::from_u8(30, 20, 52, 0.93)
        },
        if b_rec {
            Rgba::from_u8(192, 132, 252, 0.98)
        } else {
            Rgba::from_u8(136, 84, 196, 0.65)
        },
        Rgba::from_u8(250, 245, 255, 1.0),
        TextStyle::Bold,
        TextStyle::Bold,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_types::HudTriageItemDto;

    #[test]
    fn peek_and_expanded_heights_scale_for_hygiene_and_live_asks() {
        let mut ask = HudAskDto {
            ask_id: "sys-close-triage".to_string(),
            card_kind: "system_hygiene".to_string(),
            question: "Close 2 idle threads?".to_string(),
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
        assert_eq!(compute_ask_card_height(&ask, &ui, 940), PEEK_ASK_CARD_H);
        ui.expanded = true;
        assert_eq!(
            compute_ask_card_height(&ask, &ui, 940),
            116 + 2 * TRIAGE_ROW_H
        );

        ask.card_kind = "live_ask".to_string();
        ask.details = "Line 1\\nLine 2\nLine 3".to_string();
        assert_eq!(collect_ask_detail_bullets(&ask).len(), 3);
        ui.expanded = false;
        let peek_h = compute_ask_card_height(&ask, &ui, 940);
        ui.expanded = true;
        let exp_h = compute_ask_card_height(&ask, &ui, 940);
        assert!(exp_h > peek_h);
    }

    #[test]
    fn heavy_real_world_ask_wraps_full_question_and_options_without_truncation() {
        let ask = HudAskDto {
            ask_id: "ask-1a2c2989c44-1".to_string(),
            card_kind: "live_ask".to_string(),
            project: "VectorCore".to_string(),
            question: "Curate scratch/corpus_v3 (~1,000 compiler-verified, 4-bucket balanced files on disk) for both Rust + Python side-by-side now, or Rust-only first?".to_string(),
            option_a: "Both Rust + Python side-by-side (~1k verified files each + MultiPL-E Rust & HumanEval Python benches + stats; enables cross-language 128->8 expert overlap check)".to_string(),
            option_b: "Rust-only first (~1k rustc-verified files: 5-Pillar modules + HF Strandset-Rust + commented Cargo + MultiPL-E Rust bench + stats; add Python second)".to_string(),
            recommendation: "Option A — adds ~2 min CPU curation and lets us test 128->8 expert compression & bucket R2 across two languages side-by-side".to_string(),
            context_line: "scratch/corpus_v3/{rust,python}/{train,val,test,bench}/ + corpus_stats.json".to_string(),
            details: "• Rust pool (~350k toks): 100% rustc-verified.\\n• Python pool (~350k toks): 100% AST verified.".to_string(),
            live_waiting: true,
            ..Default::default()
        };

        let lay = layout_live_ask_card(&ask, false, 940);
        assert!(lay.question_h >= 40);
        assert_eq!(lay.btn_a_h, 48);
        assert_eq!(lay.btn_b_h, 48);
        assert!(
            lay.rec_line
                .as_ref()
                .is_some_and(|(side, txt)| *side == Some("a") && txt.starts_with("★ Why A:"))
        );
        let lay_narrow = layout_live_ask_card(&ask, false, 580);
        assert!(lay_narrow.total_h > lay.total_h);

        assert_eq!(
            strip_chat_title_decorations("🟠 ⚡[WORK] 48L Align Context"),
            "48L Align Context"
        );
        assert_eq!(
            strip_chat_title_decorations("[C] 🔵 📌💬[CHAT] External Expert Addition"),
            "External Expert Addition"
        );
    }
}
