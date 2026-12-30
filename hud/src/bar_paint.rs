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

/// Conservative pure-Rust word-wrap line estimator calibrated to Segoe UI DirectWrite metrics
/// (`char_px_tenths`: `80` = 8.0 DIP/char for `Title` 14pt Bold, `72` = 7.2 DIP/char for `Bold` 12.4pt,
/// `68` = 6.8 DIP/char for `Small` 12.2pt) so wrapped text blocks never run short vertically.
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

fn option_btn_height_for_lines(lines: usize) -> i32 {
    match lines {
        0 | 1 => 34,
        2 => 48,
        3 => 62,
        _ => 76,
    }
}

#[derive(Debug, Clone)]
struct LiveAskLayout {
    question_h: i32,
    rec_line: Option<(Option<&'static str>, String)>,
    rec_h: i32,
    ctx_text: String,
    ctx_h: i32,
    detail_bullets: Vec<String>,
    bullet_heights: Vec<i32>,
    details_box_h: i32,
    btn_a_h: i32,
    btn_b_h: i32,
    total_h: i32,
}

fn layout_live_ask_card(ask: &HudAskDto, expanded: bool, bar_w: i32) -> LiveAskLayout {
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
        let mut sum = 10; // top + bottom inner pad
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

    // Vertical stack inside panel_rc (`y_top + 4 .. y_top + total_h - 6`)
    let mut y = 4 + 6 + 22 + 5 + question_h; // outer_top + panel_pad + hdr_h + gap + question
    if rec_h > 0 {
        y += 3 + rec_h;
    }
    if ctx_h > 0 {
        y += 2 + ctx_h;
    }
    if details_box_h > 0 {
        y += 5 + details_box_h;
    }
    y += 7 + btn_a_h + 6 + btn_b_h + 8 + 6; // gap_btns + A + gap + B + panel_bottom_pad + outer_bottom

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
    // Strip leading `[C] ` or model tag if present
    if let Some(rest) = s.strip_prefix("[C]") {
        s = rest.trim_start();
    }
    // Strip leading project color circle emoji + optional `📌`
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
    // Strip lifecycle badge like `⚡[WORK]`, `📐[PLAN]`, `💬[CHAT]`, `✓[DONE]`, `⏸️[HOLD]`, `📋[TODO]`, `📎[INFO]`
    if let Some(bracket_end) = s.find(']')
        && bracket_end <= 16
        && s[..bracket_end].contains('[')
    {
        s = s[bracket_end + 1..].trim_start();
    }
    s.trim().to_string()
}

fn resolve_ask_chat_topic(state_snap: &HudRuntimeState, ask: &HudAskDto) -> Option<String> {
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
fn paint_live_or_parked_ask_card(
    canvas: &HudCanvas<'_>,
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
    let spine_col = Rgba::from_colorref(parse_hex_color(&ask.spine_hex, rgb(56, 189, 248)), 0.98);
    let layout = layout_live_ask_card(ask, ask_ui.expanded, w);

    // Horizontal separator below top 34px strip
    canvas.draw_line(
        (ox + 10) as f32,
        y_top as f32 + 0.5,
        (ox + w - 10) as f32,
        y_top as f32 + 0.5,
        Rgba::from_u8(148, 163, 184, 0.18),
        1.0,
    );

    // Elevated inset card surface so the Ask module pops cleanly above open drawers without background bleed
    let panel_rc = RECT {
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

    // Row 1: Header strip (status + project · chat topic on left; queue + Park/Dismiss + Details on right)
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
        let badge_rc = RECT {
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
        canvas.draw_glow_dot((cur_x + 10) as f32, hdr_cy, 2.9, Rgba::from_u8(56, 189, 248, 1.0));
        cur_x = badge_rc.right + 11;
    } else {
        let badge_rc = RECT {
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
        RECT {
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

    // Row 2: Full auto-wrapped Question (zero single-line truncation)
    let mut cur_y = hdr_y2 + 5;
    let body_hit_top = cur_y;
    canvas.draw_text(
        RECT {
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

    // Row 3: Optional Recommendation Rationale (`★ Why A/B: ...`)
    if let Some((rec_side, rec_txt)) = &layout.rec_line {
        cur_y += 3;
        let rec_fg = match *rec_side {
            Some("a") => Rgba::from_u8(125, 211, 252, 0.96),
            Some("b") => Rgba::from_u8(216, 180, 254, 0.96),
            _ => Rgba::from_u8(253, 230, 138, 0.96),
        };
        canvas.draw_text(
            RECT {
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

    // Row 4: Optional quiet hotspot path (`context_line`)
    if layout.ctx_h > 0 {
        cur_y += 2;
        canvas.draw_text(
            RECT {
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

    // Row 5 (Expanded): Wrapped bullet details box
    if layout.details_box_h > 0 {
        cur_y += 5;
        let box_rc = RECT {
            left: ox + 16,
            top: cur_y,
            right: ox + w - 16,
            bottom: cur_y + layout.details_box_h,
        };
        canvas.fill_rounded_rect(box_rc, 6.0, Rgba::from_u8(9, 14, 24, 0.82));
        canvas.fill_rounded_rect(
            RECT {
                left: box_rc.left + 2,
                top: box_rc.top + 4,
                right: box_rc.left + 5,
                bottom: box_rc.bottom - 4,
            },
            1.5,
            spine_col,
        );
        let mut by = box_rc.top + 5;
        for (bullet, &bh) in layout.detail_bullets.iter().zip(layout.bullet_heights.iter()) {
            canvas.draw_text(
                RECT {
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
            rect: RECT {
                left: ox + 16,
                top: body_hit_top,
                right: ox + w - 16,
                bottom: body_hit_bottom,
            },
            action: HudAction::ToggleAskExpand,
        });
    }

    // Row 6: Symmetrical Full-Width Stacked Option A & Option B Action Buttons
    let row_a_top = cur_y + 7;
    let rc_a = RECT {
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
    let rc_b = RECT {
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

#[allow(clippy::too_many_arguments)]
fn paint_ask_card(
    canvas: &HudCanvas<'_>,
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
    if !ask.is_system_hygiene() {
        paint_live_or_parked_ask_card(
            canvas, ox, w, y_top, card_h, ask, chat_topic, total_asks, ask_ui, hover_idx, hits,
        );
        return;
    }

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

    // Left L1 status pill + label (system_hygiene branch)
    let mut cur_x = ox + 14;
    {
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
    }

    let body_top = y_top + 28;
    let btn_bottom = y_top + card_h - 10;

    {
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
    }
}

fn compute_hygiene_btn_rects(ox: i32, w: i32, top: i32, bottom: i32) -> (RECT, RECT) {
    let inner_w = (w - 28).max(200);
    let a_w = ((inner_w - 10) * 63) / 100;
    let rc_a = RECT { left: ox + 14, top, right: ox + 14 + a_w, bottom };
    let rc_b = RECT { left: rc_a.right + 10, top, right: ox + w - 14, bottom };
    (rc_a, rc_b)
}

#[allow(clippy::too_many_arguments)]
pub fn paint_hud_frame(
    canvas: &HudCanvas<'_>,
    client: RECT,
    state_snap: &HudRuntimeState,
    minimized: bool,
    drawer: TodoDrawerState,
    selected_active_chat: Option<&str>,
    expanded_active_children: &[String],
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
    let glass_bg = if !minimized && (top_ask.is_some() || drawer.is_open()) {
        Rgba::from_u8(9, 14, 24, 0.975)
    } else {
        Rgba::from_u8(11, 16, 26, 0.94)
    };
    canvas.draw_glass_card(
        card_rc,
        card_radius,
        glass_bg,
        border_col,
        spine_col,
    );

    canvas.draw_grip_dots(ox + 10, oy + 12, Rgba::from_u8(148, 163, 184, 0.55));

    let waiting_n = state_snap
        .snapshot
        .waiting_count
        .max(state_snap.waiting_chats.len());
    let unread_fyi_n = state_snap
        .unread_chats
        .iter()
        .filter(|u| u.is_unread && !u.is_waiting)
        .count();

    if minimized {
        let c_short = match &state_snap.snapshot.token_burn {
            Some(b) => {
                let cap = if b.carbon_chat_cap == 0 { 2 } else { b.carbon_chat_cap };
                let act = b.active_chats_10m.max(b.active_carbon_count);
                if b.status == "RED_CARBON_ALARM" {
                    format!("A:{act} • !C:{}/{}", b.active_carbon_count, cap)
                } else if waiting_n > 0 {
                    format!("? {waiting_n} Wait • A:{act}")
                } else if unread_fyi_n > 0 {
                    format!("{unread_fyi_n} Unread • A:{act}")
                } else {
                    format!("A:{act} • C:{}/{}", b.active_carbon_count, cap)
                }
            }
            None if waiting_n > 0 => format!("? {waiting_n} Wait"),
            None if unread_fyi_n > 0 => format!("{unread_fyi_n} Unread"),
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
        } else if waiting_n > 0 {
            (
                Rgba::from_u8(251, 191, 36, 1.0),
                Rgba::from_u8(253, 230, 138, 1.0),
                c_short,
            )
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

    // Waiting indicator pill (`N Waiting` + amber glow dot) — shown when >= 1 chat awaits human reply.
    if waiting_n > 0 {
        let wait_lbl = format!("   {waiting_n} Waiting");
        let wait_w = if waiting_n >= 100 {
            106
        } else if waiting_n >= 10 {
            98
        } else {
            90
        };
        let idx_wait = new_hits.len();
        let rc_wait = top_row.take(wait_w);
        new_hits.push(HudHitBox {
            rect: rc_wait,
            action: HudAction::OpenWaitingChats,
        });
        canvas.draw_pill_btn(
            rc_wait,
            &wait_lbl,
            if hover_idx == Some(idx_wait) {
                Rgba::from_u8(146, 64, 14, 0.98)
            } else if chats_open {
                Rgba::from_u8(133, 77, 14, 0.96)
            } else {
                Rgba::from_u8(120, 53, 15, 0.95)
            },
            Rgba::from_u8(251, 191, 36, 0.98),
            Rgba::from_u8(254, 243, 199, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot(
            (rc_wait.left + 12) as f32,
            (rc_wait.top + rc_wait.bottom) as f32 * 0.5,
            3.2,
            Rgba::from_u8(251, 191, 36, 1.0),
        );
    }

    // Unread indicator pill (`1 Unread` + vector glow dot) — counts ONLY non-waiting FYI unread chats.
    if unread_fyi_n > 0 {
        let unread_lbl = format!("   {unread_fyi_n} Unread");
        let unread_w = if unread_fyi_n >= 100 {
            98
        } else if unread_fyi_n >= 10 {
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
        let card_h = compute_ask_card_height(ask, ask_ui, w);
        let chat_topic = resolve_ask_chat_topic(state_snap, ask);
        paint_ask_card(
            canvas,
            ox,
            w,
            drawer_top,
            card_h,
            ask,
            chat_topic.as_deref(),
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
                &state_snap.waiting_chats,
                waiting_n,
                state_snap.snapshot.token_burn.as_ref(),
                &state_snap.snapshot.focus.main_project_id,
                &state_snap.snapshot.focus.main_project_name,
                drawer.active_chats_scroll,
                drawer.active_window_dropdown_open,
                selected_active_chat,
                expanded_active_children,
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
        let extra_n = state_snap.snapshot.asks.len().saturating_sub(1);
        let queue_suffix = if extra_n > 0 {
            format!(" (+{extra_n})")
        } else {
            String::new()
        };
        if a.is_live_ask() {
            return (
                Some(Rgba::from_colorref(
                    parse_hex_color(&a.spine_hex, rgb(56, 189, 248)),
                    1.0,
                )),
                format!("AgyCockpit  •  ⚡ {} awaiting A / B{queue_suffix}", a.project),
            );
        }
        return (
            Some(Rgba::from_u8(245, 158, 11, 1.0)),
            format!("AgyCockpit  •  {} parked ask{queue_suffix}", a.project),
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
        assert_eq!(compute_ask_card_height(&ask, &ui, 940), PEEK_ASK_CARD_H);
        ui.expanded = true;
        assert_eq!(compute_ask_card_height(&ask, &ui, 940), 116 + 2 * TRIAGE_ROW_H);

        ask.card_kind = "live_ask".to_string();
        ask.details = "Line 1\\nLine 2\nLine 3".to_string();
        assert_eq!(collect_ask_detail_bullets(&ask).len(), 3);
        ui.expanded = false;
        let peek_h = compute_ask_card_height(&ask, &ui, 940);
        ui.expanded = true;
        let exp_h = compute_ask_card_height(&ask, &ui, 940);
        assert!(exp_h > peek_h, "exp_h={exp_h} should exceed peek_h={peek_h}");
    }

    #[test]
    fn heavy_real_world_ask_wraps_full_question_and_options_without_truncation() {
        let ask = HudAskDto {
            ask_id: "ask-1a2c2989c44-1".to_string(),
            card_kind: "live_ask".to_string(),
            project: "Myrmekia".to_string(),
            question: "Curate scratch/corpus_v3 (~1,000 compiler-verified, 4-bucket balanced files on disk) for both Rust + Python side-by-side now, or Rust-only first?".to_string(),
            option_a: "Both Rust + Python side-by-side (~1k verified files each + MultiPL-E Rust & HumanEval Python benches + stats; enables cross-language 128->8 expert overlap check)".to_string(),
            option_b: "Rust-only first (~1k rustc-verified files: Myrmekia 5-Pillar + HF Strandset-Rust + commented Cargo + MultiPL-E Rust bench + stats; add Python second)".to_string(),
            recommendation: "Option A — adds ~2 min CPU curation and lets us test 128->8 expert compression & bucket R2 across two languages side-by-side".to_string(),
            context_line: "scratch/corpus_v3/{rust,python}/{train,val,test,bench}/ + corpus_stats.json".to_string(),
            details: "• Rust pool (~350k toks): ~30% clean non-shader Myrmekia 5-Pillar modules + ~40% HF Strandset-Rust-v1 + ~30% comment-kept Cargo (100% rustc-verified).\\n• Python pool (~350k toks): HF opc-sft-stage2 / stack-edu docstrings + inline # comments (100% AST verified).".to_string(),
            live_waiting: true,
            ..Default::default()
        };

        let lay = layout_live_ask_card(&ask, false, 940);
        assert!(lay.question_h >= 40, "141-char question must wrap to >=2 lines");
        assert_eq!(lay.btn_a_h, 48, "160-char Option A must wrap cleanly to 2 full-width lines");
        assert_eq!(lay.btn_b_h, 48, "149-char Option B must wrap cleanly to 2 full-width lines");
        assert!(
            lay.rec_line
                .as_ref()
                .is_some_and(|(side, txt)| *side == Some("a") && txt.starts_with("★ Why A: adds ~2 min")),
            "recommendation rationale must be extracted and displayed"
        );

        let lay_exp = layout_live_ask_card(&ask, true, 940);
        assert_eq!(lay_exp.detail_bullets.len(), 2);
        assert!(lay_exp.details_box_h > 40);
        assert!(lay_exp.total_h > lay.total_h);

        // Narrow 580px laptop monitor allocates extra lines cleanly
        let lay_narrow = layout_live_ask_card(&ask, false, 580);
        assert!(lay_narrow.total_h > lay.total_h);
    }

    #[test]
    fn hygiene_buttons_and_chat_topic_stripper_work_cleanly() {
        for w in [580, 620, 940] {
            let (ha, hb) = compute_hygiene_btn_rects(0, w, 10, 48);
            assert!(ha.left >= 14 && ha.right < hb.left && hb.right == w - 14);
        }
        assert_eq!(
            strip_chat_title_decorations("🟠 ⚡[WORK] 48L Align Context"),
            "48L Align Context"
        );
        assert_eq!(
            strip_chat_title_decorations("[C] 🔵 📌💬[CHAT] External Expert Addition"),
            "External Expert Addition"
        );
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
            "AgyCockpit  •  ⚡ SpecGraph awaiting A / B"
        );
        st.snapshot.asks.push(live_ask.clone());
        assert_eq!(
            format_hud_bar_title(&st, Some(&live_ask), 4320).1,
            "AgyCockpit  •  ⚡ SpecGraph awaiting A / B (+1)"
        );
    }
}
