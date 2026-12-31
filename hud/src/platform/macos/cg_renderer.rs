//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/macos/cg_renderer.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Safe Rust `HudPainter` implementation backed by macOS CoreGraphics (`CGContext`) and AppKit SF Pro typography (`macos_hud_bridge.m`).
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::ffi::c_void, crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign}
//!    - Prohibits: server/**, tokio, axum, webview runtimes, windows crate
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Quarantine every `extern "C"` CoreGraphics call inside this module with explicit `// SAFETY:` proofs and zero `.unwrap()` / `.expect()`.
//!    - Never:     Never retain `CGContextRef` pointers past the synchronous `drawRect:` callback lifetime.
//! 4. DATA & MUTABILITY:
//!    - Owns:      Stack-local `CgCanvas` borrowing the active `CGContextRef` for a single frame.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & macOS arm64 live `NSPanel` Retina PNG verification.

use std::ffi::c_void;

use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};

unsafe extern "C" {
    fn agy_cg_fill_rect(
        ctx: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    );
    fn agy_cg_fill_rounded_rect(
        ctx: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    );
    fn agy_cg_stroke_rounded_rect(
        ctx: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        stroke_w: f32,
    );
    fn agy_cg_fill_ellipse(
        ctx: *mut c_void,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    );
    fn agy_cg_draw_line(
        ctx: *mut c_void,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        width: f32,
    );
    fn agy_cg_draw_text(
        ctx: *mut c_void,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        utf8: *const u8,
        len: usize,
        style_id: i32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        align_id: i32,
        valign_id: i32,
        wrap: bool,
        ellipsis: bool,
    );
}

/// Borrowed CoreGraphics canvas valid strictly for the duration of a single `drawRect:` call.
pub struct CgCanvas {
    ctx: *mut c_void,
}

impl CgCanvas {
    /// Creates a frame-scoped painter over a non-null `CGContextRef` provided by AppKit `drawRect:`.
    pub fn from_raw(ctx: *mut c_void) -> Option<Self> {
        if ctx.is_null() {
            None
        } else {
            Some(Self { ctx })
        }
    }
}

impl HudPainter for CgCanvas {
    fn fill_rect(&self, rc: Rect, color: Rgba) {
        let w = (rc.right - rc.left).max(0) as f32;
        let h = (rc.bottom - rc.top).max(0) as f32;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // SAFETY: `self.ctx` is a valid main-thread `CGContextRef` for the active `drawRect:` frame.
        unsafe {
            agy_cg_fill_rect(
                self.ctx,
                rc.left as f32,
                rc.top as f32,
                w,
                h,
                color.r,
                color.g,
                color.b,
                color.a,
            );
        }
    }

    fn fill_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba) {
        let w = (rc.right - rc.left).max(0) as f32;
        let h = (rc.bottom - rc.top).max(0) as f32;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // SAFETY: `self.ctx` is a valid main-thread `CGContextRef` for the active `drawRect:` frame.
        unsafe {
            agy_cg_fill_rounded_rect(
                self.ctx,
                rc.left as f32,
                rc.top as f32,
                w,
                h,
                radius,
                color.r,
                color.g,
                color.b,
                color.a,
            );
        }
    }

    fn stroke_rounded_rect(&self, rc: Rect, radius: f32, color: Rgba, stroke_w: f32) {
        let w = (rc.right - rc.left).max(0) as f32;
        let h = (rc.bottom - rc.top).max(0) as f32;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // SAFETY: `self.ctx` is a valid main-thread `CGContextRef` for the active `drawRect:` frame.
        unsafe {
            agy_cg_stroke_rounded_rect(
                self.ctx,
                rc.left as f32,
                rc.top as f32,
                w,
                h,
                radius,
                color.r,
                color.g,
                color.b,
                color.a,
                stroke_w,
            );
        }
    }

    fn fill_ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, color: Rgba) {
        if rx <= 0.0 || ry <= 0.0 {
            return;
        }
        // SAFETY: `self.ctx` is a valid main-thread `CGContextRef` for the active `drawRect:` frame.
        unsafe {
            agy_cg_fill_ellipse(
                self.ctx, cx, cy, rx, ry, color.r, color.g, color.b, color.a,
            );
        }
    }

    fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, color: Rgba, width: f32) {
        // SAFETY: `self.ctx` is a valid main-thread `CGContextRef` for the active `drawRect:` frame.
        unsafe {
            agy_cg_draw_line(
                self.ctx, x1, y1, x2, y2, color.r, color.g, color.b, color.a, width,
            );
        }
    }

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
    ) {
        if text.is_empty() {
            return;
        }
        let w = (rc.right - rc.left).max(0) as f32;
        let h = (rc.bottom - rc.top).max(0) as f32;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let style_id = match style {
            TextStyle::Small => 0,
            TextStyle::Bold => 1,
            TextStyle::Title => 2,
            TextStyle::Strike => 3,
        };
        let align_id = match align {
            TextAlign::Left => 0,
            TextAlign::Center => 1,
            TextAlign::Right => 2,
        };
        let valign_id = match valign {
            TextVAlign::Top => 0,
            TextVAlign::Center => 1,
        };
        // SAFETY: `text.as_ptr()` is valid UTF-8 for `text.len()` bytes for the duration of the synchronous call.
        unsafe {
            agy_cg_draw_text(
                self.ctx,
                rc.left as f32,
                rc.top as f32,
                w,
                h,
                text.as_ptr(),
                text.len(),
                style_id,
                color.r,
                color.g,
                color.b,
                color.a,
                align_id,
                valign_id,
                wrap,
                ellipsis,
            );
        }
    }
}
