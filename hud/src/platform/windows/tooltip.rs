//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/tooltip.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Win32 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (`MA_NOACTIVATE`) dark hover tooltip popup positioned within active monitor work bounds without stealing focus.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{ptr, sync}, crate::platform::windows::win32_ffi
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Show with `SWP_NOACTIVATE | SWP_SHOWWINDOW`, return `MA_NOACTIVATE` on `WM_MOUSEACTIVATE`, and release GDI brush/pen/font objects on `WM_DESTROY` and DPI transitions.
//!    - Never:     Never steal foreground window focus or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `TIP_HWND`, `TIP_FONT`, `TIP_BG_BRUSH`, `TIP_BORDER_PEN`, `TIP_DPI`, and `TIP_TEXT`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::win32_ffi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CS_HREDRAW, CS_VREDRAW,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, CreateWindowExW, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWORD, DefWindowProcW, DeleteDC, DeleteObject,
    DrawTextW, DwmSetWindowAttribute, EndPaint, FW_NORMAL, GetClientRect, GetMonitorInfoW, HBRUSH,
    HFONT, HGDIOBJ, HINSTANCE, HPEN, HWND, HWND_TOPMOST, IDC_ARROW, InvalidateRect, LPARAM,
    LRESULT, LoadCursorW, MA_NOACTIVATE, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RECT, RegisterClassExW, Rectangle, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SelectObject, SetBkMode, SetTextColor, SetWindowPos,
    ShowWindow, TRANSPARENT, UINT, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_PAINT,
    WNDCLASSEXW, WPARAM, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, rgb,
    to_wide,
};

static TIP_HWND: AtomicUsize = AtomicUsize::new(0);
static TIP_FONT: AtomicUsize = AtomicUsize::new(0);
static TIP_BG_BRUSH: AtomicUsize = AtomicUsize::new(0);
static TIP_BORDER_PEN: AtomicUsize = AtomicUsize::new(0);
static TIP_TEXT: Mutex<String> = Mutex::new(String::new());
static TIP_DPI: AtomicUsize = AtomicUsize::new(96);

pub fn init_tooltip_window(hinstance: HINSTANCE) {
    // SAFETY: Registers `AgyCockpitHudTooltipClass` on the UI thread and creates a hidden `WS_EX_NOACTIVATE` popup owned by `hinstance`; GDI resources are stored atomically and freed in `WM_DESTROY`.
    unsafe {
        let brush = CreateSolidBrush(rgb(15, 23, 42));
        let pen = CreatePen(PS_SOLID, 1, rgb(56, 189, 248));
        TIP_BG_BRUSH.store(brush as usize, Ordering::SeqCst);
        TIP_BORDER_PEN.store(pen as usize, Ordering::SeqCst);

        let cls = to_wide("AgyCockpitHudTooltipClass");
        let empty = to_wide("");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(tooltip_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: brush,
            lpszMenuName: null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls.as_ptr(),
            empty.as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        let pref: u32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const pref).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        TIP_HWND.store(hwnd as usize, Ordering::SeqCst);
    }
}

pub fn show_tooltip_at(
    anchor_screen_x: i32,
    anchor_bottom_y: i32,
    anchor_top_y: i32,
    dpi: u32,
    text: &str,
) {
    let hwnd = TIP_HWND.load(Ordering::SeqCst) as HWND;
    if hwnd.is_null() || text.trim().is_empty() {
        return;
    }
    let eff_dpi = if dpi >= 72 { dpi } else { 96 };
    let scale = |dip: i32| -> i32 { ((dip as f32) * (eff_dpi as f32) / 96.0).round() as i32 };
    if let Ok(mut g) = TIP_TEXT.lock() {
        *g = text.to_string();
    }
    let prev_dpi = TIP_DPI.swap(eff_dpi as usize, Ordering::SeqCst) as u32;
    let mut font = TIP_FONT.load(Ordering::SeqCst) as HFONT;
    // SAFETY: Measures single-line UTF-16 text on a temporary memory DC (`DeleteDC` cleanup), clamps to nearest monitor `rcWork`, and repositions `hwnd` via `SWP_NOACTIVATE`.
    unsafe {
        if font.is_null() || prev_dpi != eff_dpi {
            let face = to_wide("Segoe UI");
            let new_font = CreateFontW(
                -scale(12),
                0,
                0,
                0,
                FW_NORMAL,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH,
                face.as_ptr(),
            );
            let old = TIP_FONT.swap(new_font as usize, Ordering::SeqCst) as HGDIOBJ;
            if !old.is_null() {
                let _ = DeleteObject(old);
            }
            font = new_font;
        }
        let mut ps_rc = RECT {
            left: 0,
            top: 0,
            right: scale(360),
            bottom: scale(28),
        };
        let hdc = CreateCompatibleDC(null_mut());
        let old_f = SelectObject(hdc, font as HGDIOBJ);
        let wide = to_wide(text);
        DrawTextW(
            hdc,
            wide.as_ptr(),
            (wide.len().saturating_sub(1)) as i32,
            &mut ps_rc,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_f);
        let _ = DeleteDC(hdc);

        let pad_x = scale(9);
        let pad_y = scale(5);
        let tw = (ps_rc.right - ps_rc.left) + pad_x * 2;
        let th = (ps_rc.bottom - ps_rc.top) + pad_y * 2;
        let gap = scale(6);

        let mut tx = anchor_screen_x - tw / 2;
        let mut ty = anchor_bottom_y + gap;
        let probe = RECT {
            left: anchor_screen_x,
            top: anchor_top_y,
            right: anchor_screen_x + 1,
            bottom: anchor_bottom_y + 1,
        };
        let hmon = MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_null() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as DWORD,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info) != 0 {
                let w = info.rcWork;
                tx = tx.clamp(w.left + 4, (w.right - tw - 4).max(w.left + 4));
                if ty + th > w.bottom {
                    ty = (anchor_top_y - th - gap).max(w.top + 4);
                }
            }
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            tx,
            ty,
            tw,
            th,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(hwnd, null(), 1);
    }
}

use super::win32_ffi::MonitorFromRect;

pub fn hide_tooltip() {
    let hwnd = TIP_HWND.load(Ordering::SeqCst) as HWND;
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is the live tooltip window created in `init_tooltip_window`.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

unsafe extern "system" fn tooltip_wndproc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // SAFETY: Standard Win32 `BeginPaint`/`EndPaint` pair restoring all selected GDI objects before `EndPaint`.
            unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                GetClientRect(hwnd, &mut rc);
                let bg = TIP_BG_BRUSH.load(Ordering::SeqCst) as HBRUSH;
                let pen = TIP_BORDER_PEN.load(Ordering::SeqCst) as HPEN;
                let old_br = SelectObject(hdc, bg as HGDIOBJ);
                let old_pn = SelectObject(hdc, pen as HGDIOBJ);
                let _ = Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
                SelectObject(hdc, old_br);
                SelectObject(hdc, old_pn);

                let font = TIP_FONT.load(Ordering::SeqCst) as HGDIOBJ;
                let old_f = if !font.is_null() {
                    SelectObject(hdc, font)
                } else {
                    null_mut()
                };
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, rgb(226, 232, 240));
                let txt = TIP_TEXT.lock().map(|g| g.clone()).unwrap_or_default();
                let wide = to_wide(&txt);
                DrawTextW(
                    hdc,
                    wide.as_ptr(),
                    (wide.len().saturating_sub(1)) as i32,
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                if !old_f.is_null() {
                    SelectObject(hdc, old_f);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            0
        }
        WM_DESTROY => {
            for atom in [&TIP_FONT, &TIP_BG_BRUSH, &TIP_BORDER_PEN] {
                let obj = atom.swap(0, Ordering::SeqCst) as HGDIOBJ;
                if !obj.is_null() {
                    // SAFETY: Atomically takes sole ownership of cached GDI object during window teardown and frees it once.
                    unsafe {
                        let _ = DeleteObject(obj);
                    }
                }
            }
            0
        }
        // SAFETY: Delegates unhandled window messages to User32 `DefWindowProcW`.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
