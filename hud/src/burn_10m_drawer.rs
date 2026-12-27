//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/burn_10m_drawer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Calm monochrome neutral Desktop HUD pill (`10m` + 5×2-min micro-bar sparkline + weighted `k`/`M` total) and clickable top-5 burners drawer to manage quota consumption without peripheral distraction.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep the collapsed pill strictly calm monochrome slate (no red/amber/green peripheral shifting).
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use crate::d2d_renderer::{HudCanvas, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::layout::FlexRowRight;
use crate::sse_client::HudTokenBurnDto;
use crate::todo_drawer::{HudAction, HudHitBox};
use crate::win32_ffi::RECT;

pub const BURN_10M_PILL_W: i32 = 128;
pub const BURN_10M_HEADER_H: i32 = 36;
pub const BURN_10M_COL_HEADER_H: i32 = 18;
pub const BURN_10M_ROW_H: i32 = 30;
pub const BURN_10M_SUB_ROW_H: i32 = 24;
pub const BURN_10M_BOTTOM_PAD: i32 = 10;
const MAX_VISIBLE_BURNERS: usize = 5;
const MAX_VISIBLE_SUBAGENTS_PER_PARENT: usize = 4;
const MIN_BUCKET_SCALE_TOKENS: u64 = 20_000;

/// Compact human-readable token formatter (`0`, `840`, `4.2k`, `184k`, `1.4M`).
pub fn format_compact_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 10_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n < 1_000_000 {
        format!("{}k", ((n as f64) / 1_000.0).round() as u64)
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

/// Normalizes 5 × 2-min buckets into bar heights (`2..=max_h` px) using a minimum scale floor
/// so quiet 10-minute windows stay visibly low instead of faking a full-height spike.
pub fn compute_spark_bar_heights(buckets: [u64; 5], max_h: f32) -> [f32; 5] {
    let peak = buckets.into_iter().max().unwrap_or(0);
    let scale_max = peak.max(MIN_BUCKET_SCALE_TOKENS) as f32;
    let mut out = [2.0f32; 5];
    for (i, &val) in buckets.iter().enumerate() {
        let ratio = (val as f32 / scale_max).clamp(0.0, 1.0);
        let h = (ratio * max_h).round().max(2.0);
        out[i] = h.min(max_h);
    }
    out
}

pub fn compute_burn_10m_drawer_height(burn: Option<&HudTokenBurnDto>) -> i32 {
    let Some(b) = burn.filter(|b| !b.top_burners_10m.is_empty()) else {
        return BURN_10M_HEADER_H + BURN_10M_ROW_H + BURN_10M_BOTTOM_PAD;
    };
    let visible_parents = b.top_burners_10m.iter().take(MAX_VISIBLE_BURNERS);
    let mut rows_h: i32 = 0;
    for parent in visible_parents {
        rows_h += BURN_10M_ROW_H;
        let sub_cnt = parent.subagents.len().min(MAX_VISIBLE_SUBAGENTS_PER_PARENT) as i32;
        rows_h += sub_cnt * BURN_10M_SUB_ROW_H;
    }
    BURN_10M_HEADER_H + BURN_10M_COL_HEADER_H + rows_h + BURN_10M_BOTTOM_PAD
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

/// Calm neutral monochrome glass pill (`10m ▁▂▄▆█ 184k`) — zero traffic-light color shifting.
pub fn paint_burn_10m_pill(
    canvas: &HudCanvas<'_>,
    rc: RECT,
    burn: Option<&HudTokenBurnDto>,
    is_open: bool,
    is_hovered: bool,
) {
    let bg = if is_open {
        Rgba::from_u8(34, 45, 62, 0.94)
    } else if is_hovered {
        Rgba::from_u8(28, 38, 54, 0.90)
    } else {
        Rgba::from_u8(18, 25, 38, 0.78)
    };
    let border = if is_open || is_hovered {
        Rgba::from_u8(148, 163, 184, 0.62)
    } else {
        Rgba::from_u8(71, 85, 105, 0.55)
    };
    canvas.fill_rounded_rect(rc, 6.0, bg);
    canvas.stroke_rounded_rect(rc, 6.0, border, 1.0);

    // Subtle fixed window label ("10m")
    canvas.draw_text(
        RECT {
            left: rc.left + 6,
            top: rc.top,
            right: rc.left + 32,
            bottom: rc.bottom,
        },
        "10m",
        TextStyle::Small,
        Rgba::from_u8(148, 163, 184, 0.85),
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    // 5 × 2-min micro-bars (left = oldest, right = newest)
    let buckets = burn.map(|b| b.buckets_10m_2m).unwrap_or([0; 5]);
    let bar_max_h = 13.0f32;
    let heights = compute_spark_bar_heights(buckets, bar_max_h);
    let baseline_y = rc.bottom - 5;
    let bars_left = rc.left + 36;
    let bar_w = 5;
    let bar_gap = 2;

    for (i, &h) in heights.iter().enumerate() {
        let bx = bars_left + (i as i32) * (bar_w + bar_gap);
        let bh = h.round() as i32;
        let bar_rc = RECT {
            left: bx,
            top: baseline_y - bh,
            right: bx + bar_w,
            bottom: baseline_y,
        };
        let col = if buckets[i] == 0 {
            Rgba::from_u8(71, 85, 105, 0.42)
        } else if i == 4 {
            // Newest 2-min bucket brightest cool slate
            Rgba::from_u8(203, 213, 225, 0.94)
        } else {
            Rgba::from_u8(100, 116, 139, 0.72)
        };
        canvas.fill_rounded_rect(bar_rc, 1.0, col);
    }

    // Compact weighted k / M readout
    let total_lbl = match burn {
        Some(b) => format_compact_tokens(b.weighted_10m_tokens),
        None => "…".to_string(),
    };
    canvas.draw_text(
        RECT {
            left: bars_left + 5 * (bar_w + bar_gap) + 4,
            top: rc.top,
            right: rc.right - 6,
            bottom: rc.bottom,
        },
        &total_lbl,
        TextStyle::Bold,
        if is_open {
            Rgba::from_u8(241, 245, 249, 1.0)
        } else {
            Rgba::from_u8(226, 232, 240, 0.94)
        },
        TextAlign::Right,
        TextVAlign::Center,
        false,
        true,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn paint_burn_10m_drawer(
    canvas: &HudCanvas<'_>,
    ox: i32,
    width: i32,
    y_top: i32,
    burn: Option<&HudTokenBurnDto>,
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

    let hdr_y1 = y_top + 6;
    let hdr_y2 = y_top + 30;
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
            Rgba::from_u8(51, 65, 85, 0.92)
        } else {
            Rgba::from_u8(20, 28, 42, 0.78)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(148, 163, 184, 1.0),
        TextStyle::Small,
    );

    let summary = match burn {
        Some(b) => format!(
            "Last 10m Burn  •  {} eff   ·   Fresh {}  ·  Cache {} ({:.0}%)  ·  Out {}",
            format_compact_tokens(b.weighted_10m_tokens),
            format_compact_tokens(b.fresh_in_10m),
            format_compact_tokens(b.cache_read_10m),
            b.cache_hit_10m_pct,
            format_compact_tokens(b.out_10m),
        ),
        None => "Last 10m Burn  •  Waiting for telemetry…".to_string(),
    };
    canvas.draw_text(
        RECT {
            left: ox + 14,
            top: hdr_y1,
            right: hrow.remaining_right() - 8,
            bottom: hdr_y2,
        },
        &summary,
        TextStyle::Bold,
        Rgba::from_u8(203, 213, 225, 0.96),
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    let mut list_top = y_top + BURN_10M_HEADER_H;
    let burners = burn.map(|b| b.top_burners_10m.as_slice()).unwrap_or(&[]);

    if burners.is_empty() {
        canvas.draw_text(
            RECT {
                left: ox + 16,
                top: list_top,
                right: ox + width - 16,
                bottom: list_top + BURN_10M_ROW_H,
            },
            "No completed model turns in the last 10 minutes.",
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.85),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );
        return;
    }

    // Subtle table column header row aligned 1:1 with data rows
    let hdr_col_y1 = list_top;
    let hdr_col_y2 = list_top + BURN_10M_COL_HEADER_H;
    let hdr_fg = Rgba::from_u8(100, 116, 139, 0.88);
    let mut hcol = FlexRowRight::new(ox + width - 20, hdr_col_y1, hdr_col_y2, 8);
    canvas.draw_text(
        hcol.take(66),
        "AVG CTX",
        TextStyle::Small,
        hdr_fg,
        TextAlign::Right,
        TextVAlign::Center,
        false,
        true,
    );
    canvas.draw_text(
        hcol.take(46),
        "SHARE",
        TextStyle::Small,
        hdr_fg,
        TextAlign::Right,
        TextVAlign::Center,
        false,
        true,
    );
    canvas.draw_text(
        hcol.take(54),
        "BURN",
        TextStyle::Small,
        hdr_fg,
        TextAlign::Right,
        TextVAlign::Center,
        false,
        true,
    );
    canvas.draw_text(
        hcol.take(72),
        "MODEL",
        TextStyle::Small,
        hdr_fg,
        TextAlign::Center,
        TextVAlign::Center,
        false,
        true,
    );
    canvas.draw_text(
        RECT {
            left: ox + 22,
            top: hdr_col_y1,
            right: hcol.remaining_right() - 8,
            bottom: hdr_col_y2,
        },
        "CHAT",
        TextStyle::Small,
        hdr_fg,
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );
    list_top += BURN_10M_COL_HEADER_H;

    let mut cur_y = list_top;
    for (i, row) in burners.iter().take(MAX_VISIBLE_BURNERS).enumerate() {
        let ry1 = cur_y;
        let ry2 = ry1 + BURN_10M_ROW_H - 2;
        cur_y += BURN_10M_ROW_H;
        let row_rc = RECT {
            left: ox + 12,
            top: ry1,
            right: ox + width - 12,
            bottom: ry2,
        };
        let row_bg = if i % 2 == 0 {
            Rgba::from_u8(18, 26, 40, 0.56)
        } else {
            Rgba::from_u8(14, 21, 33, 0.38)
        };
        canvas.fill_rounded_rect(row_rc, 5.0, row_bg);

        // Right-aligned metrics columns: avg ctx | % share | weighted k/M | model badge
        let mut rcol = FlexRowRight::new(row_rc.right - 8, ry1 + 4, ry2 - 4, 8);

        let rc_ctx = rcol.take(66);
        let ctx_lbl = format_compact_tokens(row.avg_context);
        canvas.draw_text(
            rc_ctx,
            &ctx_lbl,
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.85),
            TextAlign::Right,
            TextVAlign::Center,
            false,
            true,
        );

        let rc_share = rcol.take(46);
        let share_lbl = format!("{:.0}%", row.share_pct);
        canvas.draw_text(
            rc_share,
            &share_lbl,
            TextStyle::Small,
            Rgba::from_u8(148, 163, 184, 0.92),
            TextAlign::Right,
            TextVAlign::Center,
            false,
            true,
        );

        let rc_tok = rcol.take(54);
        let tok_lbl = format_compact_tokens(row.weighted_tokens);
        canvas.draw_text(
            rc_tok,
            &tok_lbl,
            TextStyle::Bold,
            Rgba::from_u8(226, 232, 240, 0.98),
            TextAlign::Right,
            TextVAlign::Center,
            false,
            true,
        );

        let rc_model = rcol.take(72);
        let model_lbl = short_model_label(&row.model, row.is_carbon);
        canvas.draw_badge_pill(
            rc_model,
            &model_lbl,
            Rgba::from_u8(24, 34, 50, 0.88),
            Rgba::from_u8(71, 85, 105, 0.62),
            Rgba::from_u8(203, 213, 225, 0.95),
            TextStyle::Small,
        );

        if row.is_bloated {
            let rc_bloat = rcol.take(64);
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

        if row.is_cold_cache {
            let rc_cold = rcol.take(64);
            let cold_lbl = format!("COLD {:.0}%", row.cache_hit_pct);
            canvas.draw_badge_pill(
                rc_cold,
                &cold_lbl,
                Rgba::from_u8(68, 22, 30, 0.92),
                Rgba::from_u8(248, 113, 113, 0.88),
                Rgba::from_u8(254, 202, 202, 1.0),
                TextStyle::Small,
            );
        }

        // Subtle monochrome share bar along the bottom edge of the row
        let share_frac = (row.share_pct as f32 / 100.0).clamp(0.0, 1.0);
        let bar_full_w = (row_rc.right - row_rc.left - 8).max(0) as f32;
        let fill_w = (bar_full_w * share_frac).round() as i32;
        if fill_w > 0 {
            canvas.fill_rect(
                RECT {
                    left: row_rc.left + 4,
                    top: ry2 - 2,
                    right: row_rc.left + 4 + fill_w,
                    bottom: ry2,
                },
                Rgba::from_u8(148, 163, 184, 0.30),
            );
        }

        // Chat label on the left
        let turns_suffix = if row.turns == 1 {
            "1 turn".to_string()
        } else {
            format!("{} turns", row.turns)
        };
        let left_lbl = if row.subagent_count > 0 {
            format!("{}  ·  {} (+{} sub)", row.label, turns_suffix, row.subagent_count)
        } else {
            format!("{}  ·  {}", row.label, turns_suffix)
        };
        canvas.draw_text(
            RECT {
                left: row_rc.left + 10,
                top: ry1,
                right: rcol.remaining_right() - 8,
                bottom: ry2,
            },
            &left_lbl,
            TextStyle::Small,
            Rgba::from_u8(226, 232, 240, 0.94),
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        // Nested subagent rows indented directly under their parent
        let visible_subs = row.subagents.len().min(MAX_VISIBLE_SUBAGENTS_PER_PARENT);
        if visible_subs > 0 {
            let tree_x = (ox + 19) as f32 + 0.5;
            let tree_top = (ry2 - 1) as f32;
            let tree_bottom = (cur_y + (visible_subs as i32) * BURN_10M_SUB_ROW_H - BURN_10M_SUB_ROW_H / 2) as f32;
            canvas.draw_line(
                tree_x,
                tree_top,
                tree_x,
                tree_bottom,
                Rgba::from_u8(100, 116, 139, 0.42),
                1.0,
            );
        }
        for sub in row.subagents.iter().take(MAX_VISIBLE_SUBAGENTS_PER_PARENT) {
            let sy1 = cur_y;
            let sy2 = sy1 + BURN_10M_SUB_ROW_H - 2;
            cur_y += BURN_10M_SUB_ROW_H;

            let sub_rc = RECT {
                left: ox + 26,
                top: sy1,
                right: ox + width - 12,
                bottom: sy2,
            };
            let mid_y = ((sy1 + sy2) / 2) as f32 + 0.5;
            canvas.draw_line(
                (ox + 19) as f32 + 0.5,
                mid_y,
                (ox + 25) as f32,
                mid_y,
                Rgba::from_u8(100, 116, 139, 0.42),
                1.0,
            );
            canvas.fill_rounded_rect(sub_rc, 4.0, Rgba::from_u8(12, 19, 30, 0.50));

            let mut scol = FlexRowRight::new(sub_rc.right - 8, sy1 + 2, sy2 - 2, 8);
            let sc_ctx = scol.take(66);
            canvas.draw_text(
                sc_ctx,
                &format_compact_tokens(sub.avg_context),
                TextStyle::Small,
                Rgba::from_u8(148, 163, 184, 0.72),
                TextAlign::Right,
                TextVAlign::Center,
                false,
                true,
            );

            let sc_share = scol.take(46);
            canvas.draw_text(
                sc_share,
                &format!("{:.0}%", sub.share_pct),
                TextStyle::Small,
                Rgba::from_u8(148, 163, 184, 0.78),
                TextAlign::Right,
                TextVAlign::Center,
                false,
                true,
            );

            let sc_tok = scol.take(54);
            canvas.draw_text(
                sc_tok,
                &format_compact_tokens(sub.weighted_tokens),
                TextStyle::Small,
                Rgba::from_u8(203, 213, 225, 0.90),
                TextAlign::Right,
                TextVAlign::Center,
                false,
                true,
            );

            let sc_model = scol.take(72);
            let sub_model_lbl = short_model_label(&sub.model, sub.is_carbon);
            canvas.draw_badge_pill(
                sc_model,
                &sub_model_lbl,
                Rgba::from_u8(18, 27, 41, 0.80),
                Rgba::from_u8(71, 85, 105, 0.48),
                Rgba::from_u8(148, 163, 184, 0.92),
                TextStyle::Small,
            );

            let sub_share_frac = (sub.share_pct as f32 / 100.0).clamp(0.0, 1.0);
            let sub_bar_w = (sub_rc.right - sub_rc.left - 8).max(0) as f32;
            let sub_fill_w = (sub_bar_w * sub_share_frac).round() as i32;
            if sub_fill_w > 0 {
                canvas.fill_rect(
                    RECT {
                        left: sub_rc.left + 4,
                        top: sy2 - 1,
                        right: sub_rc.left + 4 + sub_fill_w,
                        bottom: sy2,
                    },
                    Rgba::from_u8(148, 163, 184, 0.22),
                );
            }

            let sub_turns = if sub.turns == 1 {
                "1 turn".to_string()
            } else {
                format!("{} turns", sub.turns)
            };
            let sub_lbl = format!("↳ {}  ·  {}", sub.label, sub_turns);
            canvas.draw_text(
                RECT {
                    left: sub_rc.left + 8,
                    top: sy1,
                    right: scol.remaining_right() - 8,
                    bottom: sy2,
                },
                &sub_lbl,
                TextStyle::Small,
                Rgba::from_u8(148, 163, 184, 0.92),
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
    use super::*;

    #[test]
    fn formats_compact_tokens_cleanly() {
        assert_eq!(format_compact_tokens(0), "0");
        assert_eq!(format_compact_tokens(840), "840");
        assert_eq!(format_compact_tokens(4_200), "4.2k");
        assert_eq!(format_compact_tokens(184_000), "184k");
        assert_eq!(format_compact_tokens(1_420_000), "1.4M");
    }

    #[test]
    fn spark_bars_respect_minimum_scale_floor_for_quiet_windows() {
        let quiet = compute_spark_bar_heights([0, 1_000, 0, 2_000, 5_000], 13.0);
        assert_eq!(quiet[0], 2.0);
        assert!(quiet[4] < 5.0, "quiet 5k bucket must stay visibly short");

        let busy = compute_spark_bar_heights([10_000, 20_000, 30_000, 40_000, 80_000], 13.0);
        assert_eq!(busy[4], 13.0);
        assert!(busy[1] < busy[3] && busy[3] < busy[4]);
    }

    #[test]
    fn drawer_height_clamps_to_five_rows() {
        assert_eq!(
            compute_burn_10m_drawer_height(None),
            BURN_10M_HEADER_H + BURN_10M_ROW_H + BURN_10M_BOTTOM_PAD
        );
    }

    #[test]
    fn drawer_height_includes_nested_subagent_rows() {
        use crate::sse_client::{HudBurn10mBurnerDto, HudBurn10mChildDto};
        let burn = HudTokenBurnDto {
            top_burners_10m: vec![HudBurn10mBurnerDto {
                label: "Parent".to_string(),
                subagent_count: 2,
                subagents: vec![
                    HudBurn10mChildDto { label: "self (325442)".to_string(), ..Default::default() },
                    HudBurn10mChildDto { label: "self (b7f0be)".to_string(), ..Default::default() },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            compute_burn_10m_drawer_height(Some(&burn)),
            BURN_10M_HEADER_H + BURN_10M_COL_HEADER_H + BURN_10M_ROW_H + 2 * BURN_10M_SUB_ROW_H + BURN_10M_BOTTOM_PAD
        );
    }
}
