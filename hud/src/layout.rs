//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/layout.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Right-to-left auto-layout cursor (`FlexRowRight`), modular closable `ActiveDrawer` state, and `0 Hz` idle / `5 Hz` max refresh coalescing gate.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep layout math pure and unit-testable with zero Win32 FFI coupling.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::time::{Duration, Instant};

use crate::win32_ffi::RECT;

/// Transparent outer margin around the floating glass card so soft drop shadows
/// and anti-aliased borders render cleanly inside the DirectComposition surface.
pub const SHADOW_PAD: i32 = 8;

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
/// Eliminates hardcoded `x: 701..781` pixel coordinates when adding or removing tools.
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
    pub fn take(&mut self, width: i32) -> RECT {
        let right = self.cursor_x;
        let left = right - width;
        self.cursor_x = left - self.gap;
        RECT {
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
        if !self.dirty {
            return None;
        }
        if interactive {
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
}
