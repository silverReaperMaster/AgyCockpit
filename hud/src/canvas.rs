//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/canvas.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   OS-agnostic 2D vector geometry (`Rect`), normalized color (`Rgba`), typography tokens, and `HudPainter` trait with reusable translucent glass-card, pill, checkbox, and glow-dot primitives.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::* only (100% portable core)
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep `Rect` `#[repr(C)]` `(left, top, right, bottom)` so platform backends map zero-cost to native OS rectangles while all HUD views paint through `HudPainter`.
//!    - Never:     Never introduce OS-specific FFI types or `.unwrap()` / `.expect()` into `canvas.rs`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `Rect`, `Rgba`, `TextStyle`, `TextAlign`, `TextVAlign`, and `HudPainter` default composite widget recipes.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

/// C-compatible axis-aligned integer rectangle in device-independent pixels (or physical pixels at OS boundary).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Straight-alpha sRGB color (`0.0..=1.0` channels) passed to OS vector painters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn from_u8(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: (r as f32) / 255.0,
            g: (g as f32) / 255.0,
            b: (b as f32) / 255.0,
            a,
        }
    }

    /// Parses `#RRGGBB` or `RRGGBB` hex strings into `Rgba`, returning `fallback` when malformed.
    pub fn from_hex(hex: &str, fallback: Self, a: f32) -> Self {
        let s = hex.trim().trim_start_matches('#');
        if s.len() == 6
            && let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&s[0..2], 16),
                u8::from_str_radix(&s[2..4], 16),
                u8::from_str_radix(&s[4..6], 16),
            )
        {
            return Self::from_u8(r, g, b, a);
        }
        fallback.with_alpha(a)
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStyle {
    Small,
    Bold,
    Title,
    Strike,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextVAlign {
    Top,
    Center,
}

/// Cross-platform 2D vector canvas abstraction implemented by Direct2D on Windows
/// (and CoreGraphics / Cairo-Wayland-X11 on macOS and Linux).
pub trait HudPainter {
    fn fill_rect(&self, rc: Rect, color: Rgba);
    fn fill_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba);
    fn stroke_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba, stroke_w: f32);
    fn fill_ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, color: Rgba);
    fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgba, width: f32);

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        rc: Rect,
        text: &str,
        style: TextStyle,
        color: Rgba,
        align: TextAlign,
        valign: TextVAlign,
        wrap: bool,
        ellipsis: bool,
    );

    /// Draws the main floating translucent glass card with soft multi-layer outer drop shadow,
    /// subtle 1px top specular highlight, crisp left accent spine, and anti-aliased border.
    fn draw_glass_card(&self, rc: Rect, radius: f32, bg: Rgba, border: Rgba, spine_col: Rgba) {
        for (spread, y_off, alpha) in [(6, 3, 0.10), (4, 2, 0.16), (2, 1, 0.22)] {
            let shadow_rc = Rect {
                left: rc.left - spread,
                top: rc.top - spread + y_off,
                right: rc.right + spread,
                bottom: rc.bottom + spread + y_off,
            };
            self.fill_rounded_rect(
                shadow_rc,
                radius + (spread as f32) * 0.6,
                Rgba::from_u8(2, 6, 14, alpha),
            );
        }

        self.fill_rounded_rect(rc, radius, bg);

        self.draw_line(
            rc.left as f32 + radius,
            rc.top as f32 + 1.0,
            rc.right as f32 - radius,
            rc.top as f32 + 1.0,
            Rgba::from_u8(255, 255, 255, 0.11),
            1.0,
        );

        let spine_rc = Rect {
            left: rc.left + 2,
            top: rc.top + 5,
            right: rc.left + 5,
            bottom: rc.bottom - 5,
        };
        self.fill_rounded_rect(spine_rc, 1.5, spine_col);
        self.stroke_rounded_rect(rc, radius, border, 1.0);
    }

    /// Draws an anti-aliased glowing status dot (soft outer halo + solid core).
    fn draw_glow_dot(&self, cx: f32, cy: f32, r: f32, color: Rgba) {
        self.fill_ellipse(cx, cy, r + 2.8, r + 2.8, color.with_alpha(0.24));
        self.fill_ellipse(cx, cy, r, r, color);
    }

    fn draw_grip_dots(&self, left: i32, top: i32, color: Rgba) {
        for gx in [0.0f32, 4.5] {
            for gy in [0.0f32, 5.0, 10.0] {
                self.fill_ellipse(left as f32 + gx, top as f32 + gy, 1.15, 1.15, color);
            }
        }
    }

    fn draw_pause_icon(&self, x: i32, y: i32, color: Rgba) {
        let b1 = Rect {
            left: x,
            top: y,
            right: x + 2,
            bottom: y + 9,
        };
        let b2 = Rect {
            left: x + 4,
            top: y,
            right: x + 6,
            bottom: y + 9,
        };
        self.fill_rounded_rect(b1, 1.0, color);
        self.fill_rounded_rect(b2, 1.0, color);
    }

    fn draw_pill_btn(
        &self,
        rc: Rect,
        label: &str,
        bg: Rgba,
        border: Rgba,
        fg: Rgba,
        style: TextStyle,
    ) {
        self.fill_rounded_rect(rc, 7.0, bg);
        self.draw_line(
            rc.left as f32 + 6.0,
            rc.top as f32 + 1.0,
            rc.right as f32 - 6.0,
            rc.top as f32 + 1.0,
            Rgba::from_u8(255, 255, 255, 0.08),
            1.0,
        );
        self.stroke_rounded_rect(rc, 7.0, border, 1.0);
        let text_rc = Rect {
            left: rc.left + 4,
            top: rc.top,
            right: rc.right - 4,
            bottom: rc.bottom,
        };
        self.draw_text(
            text_rc,
            label,
            style,
            fg,
            TextAlign::Center,
            TextVAlign::Center,
            false,
            true,
        );
    }

    fn draw_badge_pill(
        &self,
        rc: Rect,
        label: &str,
        bg: Rgba,
        border: Rgba,
        fg: Rgba,
        style: TextStyle,
    ) {
        self.fill_rounded_rect(rc, 5.5, bg);
        self.stroke_rounded_rect(rc, 5.5, border, 1.0);
        let text_rc = Rect {
            left: rc.left + 3,
            top: rc.top,
            right: rc.right - 3,
            bottom: rc.bottom,
        };
        self.draw_text(
            text_rc,
            label,
            style,
            fg,
            TextAlign::Center,
            TextVAlign::Center,
            false,
            true,
        );
    }

    fn draw_checkbox(&self, rc: Rect, checked: bool, top_focus: bool, hovered: bool) {
        let (bg, border) = if checked {
            (
                Rgba::from_u8(22, 163, 74, 0.95),
                Rgba::from_u8(74, 222, 128, 1.0),
            )
        } else if hovered {
            (
                Rgba::from_u8(20, 42, 70, 0.95),
                Rgba::from_u8(56, 189, 248, 1.0),
            )
        } else if top_focus {
            (
                Rgba::from_u8(36, 26, 14, 0.92),
                Rgba::from_u8(245, 158, 11, 0.95),
            )
        } else {
            (
                Rgba::from_u8(13, 19, 31, 0.90),
                Rgba::from_u8(100, 116, 139, 0.85),
            )
        };

        self.fill_rounded_rect(rc, 4.5, bg);
        self.stroke_rounded_rect(rc, 4.5, border, 1.2);

        if checked {
            let l = rc.left as f32;
            let t = rc.top as f32;
            let w = (rc.right - rc.left) as f32;
            let h = (rc.bottom - rc.top) as f32;
            let white = Rgba::from_u8(255, 255, 255, 1.0);
            self.draw_line(
                l + w * 0.24,
                t + h * 0.52,
                l + w * 0.43,
                t + h * 0.72,
                white,
                1.8,
            );
            self.draw_line(
                l + w * 0.43,
                t + h * 0.72,
                l + w * 0.78,
                t + h * 0.30,
                white,
                1.8,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_multiline_btn(
        &self,
        rc: Rect,
        badge: Option<(&str, Rgba, Rgba)>,
        label: &str,
        bg: Rgba,
        border: Rgba,
        fg: Rgba,
        style_badge: TextStyle,
        style_text: TextStyle,
    ) {
        let is_rec = badge.is_some_and(|(t, _, _)| t.contains('★') || t.contains("REC"));
        self.fill_rounded_rect(rc, 7.5, bg);
        self.draw_line(
            rc.left as f32 + 7.0,
            rc.top as f32 + 1.0,
            rc.right as f32 - 7.0,
            rc.top as f32 + 1.0,
            Rgba::from_u8(255, 255, 255, if is_rec { 0.13 } else { 0.07 }),
            1.0,
        );
        self.stroke_rounded_rect(rc, 7.5, border, if is_rec { 1.35 } else { 1.0 });

        let mut text_left = rc.left + 10;
        if let Some((b_txt, b_bg, b_fg)) = badge {
            let b_w = ((b_txt.chars().count() as i32) * 7 + 14).clamp(26, 56);
            let btn_h = rc.bottom - rc.top;
            let b_top = if btn_h >= 56 {
                rc.top + 8
            } else {
                (rc.top + rc.bottom) / 2 - 9
            };
            let b_rc = Rect {
                left: rc.left + 8,
                top: b_top,
                right: rc.left + 8 + b_w,
                bottom: b_top + 18,
            };
            self.draw_badge_pill(b_rc, b_txt, b_bg, b_fg, b_fg, style_badge);
            text_left = b_rc.right + 9;
        }

        let trc = Rect {
            left: text_left,
            top: rc.top + 3,
            right: rc.right - 10,
            bottom: rc.bottom - 3,
        };
        self.draw_text(
            trc,
            label,
            style_text,
            fg,
            TextAlign::Left,
            TextVAlign::Center,
            true,
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_uses_half_open_bounds_and_rgba_parses_hex() {
        let rc = Rect {
            left: 10,
            top: 20,
            right: 50,
            bottom: 40,
        };
        assert!(rc.contains(10, 20));
        assert!(rc.contains(49, 39));
        assert!(!rc.contains(50, 20));
        assert!(!rc.contains(10, 40));

        let fallback = Rgba::from_u8(56, 189, 248, 1.0);
        let parsed = Rgba::from_hex("#22c55e", fallback, 0.95);
        assert!((parsed.r - (0x22 as f32 / 255.0)).abs() < 1e-4);
        assert!((parsed.g - (0xc5 as f32 / 255.0)).abs() < 1e-4);
        assert!((parsed.a - 0.95).abs() < 1e-4);
        let bad = Rgba::from_hex("invalid", fallback, 0.5);
        assert!((bad.a - 0.5).abs() < 1e-4);
    }
}
