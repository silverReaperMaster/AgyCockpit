//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/spark_popup.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   4-second `[+Todo/Spark]` topmost input popup capturing `GetForegroundWindow()`, dumping text to `TODOS.md`, and restoring previous app focus.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use crate::sse_client::{SharedHudState, fire_quick_todo};
use crate::win32_ffi::*;

const GWLP_WNDPROC: i32 = -4;

static POPUP_HWND: AtomicUsize = AtomicUsize::new(0);
static EDIT_HWND: AtomicUsize = AtomicUsize::new(0);
static PREV_FG_HWND: AtomicUsize = AtomicUsize::new(0);
static ORIG_EDIT_PROC: AtomicIsize = AtomicIsize::new(0);
static MAIN_BAR_HWND: AtomicUsize = AtomicUsize::new(0);
static SPARK_FONT: AtomicUsize = AtomicUsize::new(0);
static SPARK_BG_BRUSH: AtomicUsize = AtomicUsize::new(0);

static mut SHARED_REF: Option<SharedHudState> = None;

pub fn init_spark_popup(hinstance: HINSTANCE, main_bar_hwnd: HWND, shared: SharedHudState) {
    MAIN_BAR_HWND.store(main_bar_hwnd as usize, Ordering::SeqCst);
    unsafe {
        SHARED_REF = Some(shared);
        let brush = CreateSolidBrush(rgb(19, 25, 38));
        SPARK_BG_BRUSH.store(brush as usize, Ordering::SeqCst);

        let cls_name = to_wide("AgyCockpitSparkPopupClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(spark_popup_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: brush,
            lpszMenuName: null(),
            lpszClassName: cls_name.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let title = to_wide("Todo / Spark");
        let popup = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            560,
            40,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        let pref: u32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            popup,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        POPUP_HWND.store(popup as usize, Ordering::SeqCst);

        let edit_cls = to_wide("EDIT");
        let empty = to_wide("");
        let edit = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            empty.as_ptr(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL,
            10,
            8,
            540,
            24,
            popup,
            null_mut(),
            hinstance,
            null_mut(),
        );
        let cue = to_wide("Add todo or spark… (Enter saves • Esc cancels)");
        SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
        let face = to_wide("Segoe UI");
        let font = CreateFontW(
            -14,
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
        SPARK_FONT.store(font as usize, Ordering::SeqCst);
        SendMessageW(edit, WM_SETFONT, font as usize, 1);

        let prev_proc = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_subclass_proc as *const () as isize);
        ORIG_EDIT_PROC.store(prev_proc, Ordering::SeqCst);
        EDIT_HWND.store(edit as usize, Ordering::SeqCst);
    }
}

/// Opens the 4-second `+Todo/Spark` input bar right underneath the Desktop HUD strip, scaled for the active monitor DPI.
pub fn open_spark_at(x: i32, y: i32, dpi: u32) {
    let popup = POPUP_HWND.load(Ordering::SeqCst) as HWND;
    let edit = EDIT_HWND.load(Ordering::SeqCst) as HWND;
    if popup.is_null() || edit.is_null() {
        return;
    }
    let eff_dpi = if dpi >= 72 { dpi } else { 96 };
    let scale = |dip: i32| -> i32 { ((dip as f32) * (eff_dpi as f32) / 96.0).round() as i32 };
    let w = scale(560);
    let h = scale(40);
    let pad_x = scale(10);
    let pad_y = scale(8);
    let edit_w = (w - pad_x * 2).max(40);
    let edit_h = (h - pad_y * 2).max(16);
    unsafe {
        let prev = GetForegroundWindow();
        if prev != popup && prev != (MAIN_BAR_HWND.load(Ordering::SeqCst) as HWND) {
            PREV_FG_HWND.store(prev as usize, Ordering::SeqCst);
        }
        let face = to_wide("Segoe UI");
        let new_font = CreateFontW(
            -scale(14),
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
        let old_font = SPARK_FONT.swap(new_font as usize, Ordering::SeqCst) as HGDIOBJ;
        SendMessageW(edit, WM_SETFONT, new_font as usize, 1);
        if !old_font.is_null() {
            DeleteObject(old_font);
        }
        let empty = to_wide("");
        SetWindowTextW(edit, empty.as_ptr());
        SetWindowPos(edit, null_mut(), pad_x, pad_y, edit_w, edit_h, SWP_NOZORDER);
        SetWindowPos(popup, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        ShowWindow(popup, SW_SHOW);
        SetForegroundWindow(popup);
        SetFocus(edit);
    }
}

fn close_popup_without_focus_restore() {
    let popup = POPUP_HWND.load(Ordering::SeqCst) as HWND;
    if !popup.is_null() {
        unsafe {
            ShowWindow(popup, SW_HIDE);
        }
    }
    PREV_FG_HWND.store(0, Ordering::SeqCst);
}

fn close_and_restore_focus() {
    let popup = POPUP_HWND.load(Ordering::SeqCst) as HWND;
    if !popup.is_null() {
        unsafe {
            ShowWindow(popup, SW_HIDE);
        }
    }
    let prev = PREV_FG_HWND.swap(0, Ordering::SeqCst) as HWND;
    if !prev.is_null() {
        unsafe {
            SetForegroundWindow(prev);
        }
    }
}

fn submit_and_close() {
    let edit = EDIT_HWND.load(Ordering::SeqCst) as HWND;
    if !edit.is_null() {
        unsafe {
            let len = GetWindowTextLengthW(edit);
            if len > 0 {
                let mut buf = vec![0u16; (len as usize) + 2];
                let n = GetWindowTextW(edit, buf.as_mut_ptr(), len + 1);
                if n > 0 {
                    let txt = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
                    #[allow(static_mut_refs)]
                    if !txt.is_empty()
                        && let Some(shared) = SHARED_REF.clone()
                    {
                        fire_quick_todo(shared, MAIN_BAR_HWND.load(Ordering::SeqCst), txt);
                    }
                }
            }
        }
    }
    close_and_restore_focus();
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN {
        if wparam == VK_RETURN {
            submit_and_close();
            return 0;
        }
        if wparam == VK_ESCAPE {
            close_and_restore_focus();
            return 0;
        }
    }
    if msg == WM_CHAR && (wparam == VK_RETURN || wparam == VK_ESCAPE) {
        return 0;
    }
    let orig_bits = ORIG_EDIT_PROC.load(Ordering::SeqCst);
    if orig_bits != 0 {
        let orig: WNDPROC = unsafe { std::mem::transmute(orig_bits) };
        unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

unsafe extern "system" fn spark_popup_wndproc(
    hwnd: HWND,
    msg: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetBkColor(hdc, rgb(19, 25, 38));
                SetTextColor(hdc, rgb(241, 245, 249));
            }
            SPARK_BG_BRUSH.load(Ordering::SeqCst) as LRESULT
        }
        WM_ACTIVATE => {
            if (wparam & 0xFFFF) == WA_INACTIVE {
                close_popup_without_focus_restore();
            }
            0
        }
        WM_DESTROY => {
            let f = SPARK_FONT.swap(0, Ordering::SeqCst) as HGDIOBJ;
            if !f.is_null() {
                unsafe {
                    DeleteObject(f);
                }
            }
            let b = SPARK_BG_BRUSH.swap(0, Ordering::SeqCst) as HGDIOBJ;
            if !b.is_null() {
                unsafe {
                    DeleteObject(b);
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
