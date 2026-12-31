//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/layout.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable HUD layout geometry (`FlexRowRight`, `ActiveDrawer`), `0 Hz` idle / `5 Hz` max passive refresh coalescing (`RefreshGate`), and multi-monitor DPI placement/clamping math.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::time, crate::canvas::Rect
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep all layout, DPI scaling, multi-monitor placement, and `0 Hz` idle refresh-gate math pure and deterministically unit-testable on every OS.
//!    - Never:     Never introduce OS window handles or `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `ActiveDrawer`, `FlexRowRight`, `RefreshGate`, and HUD bar dimension/clamping constants.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

#![cfg_attr(not(windows), allow(dead_code))]

use std::time::{Duration, Instant};

use crate::canvas::Rect;

/// Transparent outer margin around the floating glass card so soft drop shadows
/// and anti-aliased borders render cleanly inside the composited surface.
pub const SHADOW_PAD: i32 = 8;

/// Standard expanded HUD bar width in device-independent pixels.
pub const BAR_WIDTH: i32 = 940;

/// Compact minimized HUD pill width in device-independent pixels.
pub const MINI_BAR_WIDTH: i32 = 188;

/// Collapsed single-row HUD bar height in device-independent pixels.
pub const COLLAPSED_HEIGHT: i32 = 34;

/// Default maximum passive refresh cadence (`5 Hz` = 200 ms between coalesced paints).
pub const DEFAULT_PASSIVE_INTERVAL: Duration = Duration::from_millis(200);

/// Modular closable drawer host slot below the main floating bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveDrawer {
    #[default]
    None,
    Todos,
    ActiveChats,
    Burn10m,
}

impl ActiveDrawer {
    pub fn is_open(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn toggle(&mut self, target: Self) {
        if *self == target {
            *self = Self::None;
        } else {
            *self = target;
        }
    }

    pub fn close(&mut self) {
        *self = Self::None;
    }
}

/// Right-to-left auto-layout cursor for top-bar pills and icon buttons.
#[derive(Debug, Clone, Copy)]
pub struct FlexRowRight {
    cursor_x: i32,
    top: i32,
    bottom: i32,
    gap: i32,
}

impl FlexRowRight {
    pub fn new(right_edge: i32, top: i32, bottom: i32, gap: i32) -> Self {
        Self {
            cursor_x: right_edge,
            top,
            bottom,
            gap,
        }
    }

    /// Allocates a slot of `width` pixels from the current right edge and shifts left.
    pub fn take(&mut self, width: i32) -> Rect {
        let right = self.cursor_x;
        let left = right - width;
        self.cursor_x = left - self.gap;
        Rect {
            left,
            top: self.top,
            right,
            bottom: self.bottom,
        }
    }

    /// Returns the safe maximum `x` coordinate for left-aligned text before the first pill.
    pub fn remaining_right(&self) -> i32 {
        self.cursor_x
    }
}

/// Dirty-flag refresh gate enforcing `0 Hz` when idle and a configurable max Hz cap
/// (`5 Hz` default) for passive SSE/timer bursts while allowing immediate interactive paints.
#[derive(Debug, Clone, Copy)]
pub struct RefreshGate {
    min_interval: Duration,
    dirty: bool,
    last_present: Option<Instant>,
}

impl RefreshGate {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            dirty: true,
            last_present: None,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns `None` if ready to paint right now, or `Some(delay_ms)` to coalesce into a timer.
    pub fn next_paint_delay_ms(&self, now: Instant, interactive: bool) -> Option<u32> {
        if !self.dirty || interactive {
            return None;
        }
        let last = self.last_present?;
        let elapsed = now.saturating_duration_since(last);
        if elapsed >= self.min_interval {
            None
        } else {
            let rem = self.min_interval - elapsed;
            Some(rem.as_millis().clamp(1, u32::MAX as u128) as u32)
        }
    }

    pub fn record_present(&mut self, now: Instant) {
        self.dirty = false;
        self.last_present = Some(now);
    }
}

pub fn scale_px(dip: i32, dpi: u32) -> i32 {
    let eff = if dpi >= 72 { dpi } else { 96 };
    ((dip as f32) * (eff as f32) / 96.0).round() as i32
}

pub fn unscale_px(px: i32, dpi: u32) -> i32 {
    let eff = if dpi >= 72 { dpi } else { 96 };
    ((px as f32) * 96.0 / (eff as f32)).round() as i32
}

pub fn clamp_bar_fully_visible(
    x: i32,
    y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    work: Rect,
) -> (i32, i32) {
    let max_x = (work.right - bar_px_w).max(work.left);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

pub fn compute_default_hud_pos(
    monitors: &[(Rect, bool)],
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
) -> (i32, i32) {
    let margin = scale_px(16, dpi);
    let top_off = scale_px(36, dpi);
    if let Some(&(sec_work, _)) = monitors.iter().find(|&&(_, is_pri)| !is_pri) {
        return clamp_bar_fully_visible(
            sec_work.left + margin,
            sec_work.top + top_off,
            bar_px_w,
            bar_px_h,
            sec_work,
        );
    }
    if let Some(&(pri_work, _)) = monitors.first() {
        return clamp_bar_fully_visible(
            pri_work.right - bar_px_w - margin,
            pri_work.top + top_off,
            bar_px_w,
            bar_px_h,
            pri_work,
        );
    }
    (margin, top_off)
}

fn intersection_area(a: Rect, b: Rect) -> i64 {
    let ix = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let iy = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    ix * iy
}

pub fn is_bar_visible_on_any_monitor(
    x: i32,
    y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    monitors: &[(Rect, bool)],
) -> bool {
    let rect = Rect {
        left: x,
        top: y,
        right: x + bar_px_w.max(1),
        bottom: y + bar_px_h.max(1),
    };
    let bar_area = ((bar_px_w.max(1) as i64) * (bar_px_h.max(1) as i64)).max(1);
    monitors
        .iter()
        .any(|&(work, _)| intersection_area(rect, work) * 2 >= bar_area)
}

pub fn clamp_bar_to_work_rect(x: i32, y: i32, work: Rect) -> (i32, i32) {
    let min_x = work.left - BAR_WIDTH + 120;
    let max_x = (work.right - 120).max(min_x);
    let max_y = (work.bottom - COLLAPSED_HEIGHT).max(work.top);
    (x.clamp(min_x, max_x), y.clamp(work.top, max_y))
}

pub fn clamp_bar_drag_grab(
    x: i32,
    y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
    work: Rect,
) -> (i32, i32) {
    let grab = scale_px(120, dpi);
    let min_x = work.left - bar_px_w + grab;
    let max_x = (work.right - grab).max(min_x);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(min_x, max_x), y.clamp(work.top, max_y))
}

pub fn compute_spark_popup_pos_dpi(
    bar_x: i32,
    bar_y: i32,
    bar_px_w: i32,
    bar_px_h: i32,
    dpi: u32,
    work: Option<Rect>,
) -> (i32, i32) {
    let spark_w = scale_px(560, dpi);
    let spark_h = scale_px(40, dpi);
    let gap = scale_px(6, dpi);
    let mut x = bar_x + bar_px_w - spark_w;
    let mut y = bar_y + bar_px_h + gap;
    if let Some(w) = work {
        x = x.clamp(w.left, (w.right - spark_w).max(w.left));
        if y + spark_h > w.bottom {
            y = (bar_y - spark_h - gap).max(w.top);
        }
        y = y.clamp(w.top, (w.bottom - spark_h).max(w.top));
    }
    (x, y)
}

pub fn clamp_mini_to_work_rect_dpi(
    x: i32,
    y: i32,
    mini_px_w: i32,
    bar_px_h: i32,
    work: Rect,
) -> (i32, i32) {
    let max_x = (work.right - mini_px_w).max(work.left);
    let max_y = (work.bottom - bar_px_h).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

pub fn effective_bar_dip_width_for_work(work: Option<Rect>, dpi: u32) -> i32 {
    if let Some(w) = work {
        let work_dip_w = unscale_px(w.right - w.left, dpi);
        (work_dip_w - 16).clamp(580, BAR_WIDTH)
    } else {
        BAR_WIDTH
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_row_right_packs_pills_without_overlap() {
        let mut row = FlexRowRight::new(934, 5, 29, 6);
        let hide = row.take(27);
        let todos = row.take(114);
        let burn = row.take(80);

        assert_eq!((hide.left, hide.right), (907, 934));
        assert_eq!((todos.left, todos.right), (787, 901));
        assert_eq!((burn.left, burn.right), (701, 781));
        assert_eq!(row.remaining_right(), 695);
    }

    #[test]
    fn active_drawer_toggles_and_closes_cleanly() {
        let mut d = ActiveDrawer::None;
        assert!(!d.is_open());
        d.toggle(ActiveDrawer::Todos);
        assert_eq!(d, ActiveDrawer::Todos);
        assert!(d.is_open());
        d.toggle(ActiveDrawer::Todos);
        assert_eq!(d, ActiveDrawer::None);
    }

    #[test]
    fn refresh_gate_coalesces_passive_bursts_at_5hz_and_allows_interactive() {
        let mut gate = RefreshGate::new(DEFAULT_PASSIVE_INTERVAL);
        let t0 = Instant::now();
        assert_eq!(gate.next_paint_delay_ms(t0, false), None);
        gate.record_present(t0);
        assert!(!gate.is_dirty());

        gate.mark_dirty();
        let t50 = t0 + Duration::from_millis(50);
        assert_eq!(gate.next_paint_delay_ms(t50, false), Some(150));
        assert_eq!(gate.next_paint_delay_ms(t50, true), None);

        let t210 = t0 + Duration::from_millis(210);
        assert_eq!(gate.next_paint_delay_ms(t210, false), None);
    }

    #[test]
    fn clamp_and_default_placement_handle_single_and_multi_monitors() {
        let primary = Rect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1400,
        };
        assert_eq!(clamp_bar_to_work_rect(0, 0, primary), (0, 0));
        assert_eq!(
            clamp_bar_to_work_rect(-9999, -50, primary),
            (120 - BAR_WIDTH, 0)
        );

        let one_mon = vec![(
            Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            true,
        )];
        let (x1, y1) = compute_default_hud_pos(&one_mon, BAR_WIDTH, COLLAPSED_HEIGHT, 96);
        assert!(x1 >= 0 && x1 + BAR_WIDTH <= 1920);
        assert!(y1 >= 0 && y1 + COLLAPSED_HEIGHT <= 1040);

        let dual_right = vec![
            (primary, true),
            (
                Rect {
                    left: 2560,
                    top: 0,
                    right: 5120,
                    bottom: 1400,
                },
                false,
            ),
        ];
        assert_eq!(
            compute_default_hud_pos(&dual_right, BAR_WIDTH, COLLAPSED_HEIGHT, 96),
            (2576, 36)
        );
        assert_eq!(scale_px(940, 144), 1410);
        assert_eq!(unscale_px(1410, 144), 940);
    }

    #[test]
    fn spark_popup_and_mini_pill_stay_within_work_area() {
        let mon = Rect {
            left: 2560,
            top: 0,
            right: 5120,
            bottom: 1400,
        };
        assert_eq!(
            compute_spark_popup_pos_dpi(2576, 48, BAR_WIDTH, COLLAPSED_HEIGHT, 96, Some(mon)),
            (2576 + BAR_WIDTH - 560, 48 + COLLAPSED_HEIGHT + 6)
        );
        assert_eq!(
            compute_spark_popup_pos_dpi(2576, 1360, BAR_WIDTH, COLLAPSED_HEIGHT, 96, Some(mon)),
            (2576 + BAR_WIDTH - 560, 1360 - 40 - 6)
        );
        assert_eq!(
            clamp_mini_to_work_rect_dpi(6000, -20, MINI_BAR_WIDTH, COLLAPSED_HEIGHT, mon),
            (5120 - MINI_BAR_WIDTH, 0)
        );
    }
}
