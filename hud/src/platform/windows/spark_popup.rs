//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/spark_popup.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Win32 `[+ Add Todo]` topmost quick-entry popup capturing `GetForegroundWindow()`, appending text to `TODOS.md` on `Enter`, and restoring the previous foreground app's keyboard focus.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{ptr, sync}, crate::sse_client, crate::state_types, crate::platform::windows::win32_ffi
//!    - Prohibits: server/**, tokio, axum, webview runtimes, `static mut` globals
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Store `SharedHudState` in a thread-safe `OnceLock` (zero `static mut`), restore `PREV_FG_HWND` on `Enter`/`Esc`, and clean up `SPARK_FONT` and `SPARK_BG_BRUSH` on `WM_DESTROY`.
//!    - Never:     Never use `static mut` references or `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `POPUP_HWND`, `EDIT_HWND`, `PREV_FG_HWND`, `ORIG_EDIT_PROC`, `SPARK_FONT`, `SPARK_BG_BRUSH`, and `SHARED_STATE`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use crate::sse_client::fire_quick_todo;
use crate::state_types::SharedHudState;

use super::win32_ffi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CS_HREDRAW, CS_VREDRAW, CallWindowProcW, CreateFontW,
    CreateSolidBrush, CreateWindowExW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DefWindowProcW, DeleteObject,
    DwmSetWindowAttribute, EM_SETCUEBANNER,
    ES_AUTOHSCROLL, FW_NORMAL, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, HDC,
    HGDIOBJ, HINSTANCE, HWND, HWND_TOPMOST, IDC_ARROW, LPARAM, LRESULT, LoadCursorW,
    OUT_DEFAULT_PRECIS, RegisterClassExW, SW_HIDE, SW_SHOW, SWP_NOZORDER, SWP_SHOWWINDOW,
    SendMessageW, SetBkColor, SetFocus, SetForegroundWindow, SetTextColor, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, UINT, VK_ESCAPE, VK_RETURN, WA_INACTIVE,
    WM_ACTIVATE, WM_CHAR, WM_CTLCOLOREDIT, WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WNDCLASSEXW,
    WNDPROC, WPARAM, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, rgb,
    to_wide,
};

const GWLP_WNDPROC: i32 = -4;

static POPUP_HWND: AtomicUsize = AtomicUsize::new(0);
static EDIT_HWND: AtomicUsize = AtomicUsize::new(0);
static PREV_FG_HWND: AtomicUsize = AtomicUsize::new(0);
static ORIG_EDIT_PROC: AtomicIsize = AtomicIsize::new(0);
static MAIN_BAR_HWND: AtomicUsize = AtomicUsize::new(0);
static SPARK_FONT: AtomicUsize = AtomicUsize::new(0);
static SPARK_BG_BRUSH: AtomicUsize = AtomicUsize::new(0);
static SHARED_STATE: OnceLock<SharedHudState> = OnceLock::new();

pub fn init_spark_popup(hinstance: HINSTANCE, main_bar_hwnd: HWND, shared: SharedHudState) {
    MAIN_BAR_HWND.store(main_bar_hwnd as usize, Ordering::SeqCst);
    let _ = SHARED_STATE.set(shared);

    // SAFETY: Registers `AgyCockpitSparkPopupClass`, creates the hidden topmost popup + child Win32 `EDIT` control, and subclasses the `EDIT` window procedure on the UI thread.
    unsafe {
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

        let title = to_wide("Quick Todo");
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
            (&raw const pref).cast(),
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
        let cue = to_wide("Add todo… (Enter saves • Esc cancels)");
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

        let prev_proc = SetWindowLongPtrW(
            edit,
            GWLP_WNDPROC,
            edit_subclass_proc as *const () as isize,
        );
        ORIG_EDIT_PROC.store(prev_proc, Ordering::SeqCst);
        EDIT_HWND.store(edit as usize, Ordering::SeqCst);
    }
}

/// Opens the `+Todo/Spark` input bar underneath the Desktop HUD strip, scaled for the active monitor DPI.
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
    // SAFETY: Captures current foreground HWND, updates DPI-scaled font (`DeleteObject` on prior font), clears edit text, and shows popup on the UI thread.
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
            let _ = DeleteObject(old_font);
        }
        let empty = to_wide("");
        let _ = SetWindowTextW(edit, empty.as_ptr());
        let _ = SetWindowPos(edit, null_mut(), pad_x, pad_y, edit_w, edit_h, SWP_NOZORDER);
        let _ = SetWindowPos(popup, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        let _ = ShowWindow(popup, SW_SHOW);
        let _ = SetForegroundWindow(popup);
        let _ = SetFocus(edit);
    }
}

fn close_popup_without_focus_restore() {
    let popup = POPUP_HWND.load(Ordering::SeqCst) as HWND;
    if !popup.is_null() {
        // SAFETY: Hides live popup window created in `init_spark_popup`.
        unsafe {
            let _ = ShowWindow(popup, SW_HIDE);
        }
    }
    PREV_FG_HWND.store(0, Ordering::SeqCst);
}

fn close_and_restore_focus() {
    let popup = POPUP_HWND.load(Ordering::SeqCst) as HWND;
    if !popup.is_null() {
        // SAFETY: Hides live popup window before restoring prior foreground window.
        unsafe {
            let _ = ShowWindow(popup, SW_HIDE);
        }
    }
    let prev = PREV_FG_HWND.swap(0, Ordering::SeqCst) as HWND;
    if !prev.is_null() {
        // SAFETY: `SetForegroundWindow` ignores stale HWNDs safely if the prior window closed in the meantime.
        unsafe {
            let _ = SetForegroundWindow(prev);
        }
    }
}

fn submit_and_close() {
    let edit = EDIT_HWND.load(Ordering::SeqCst) as HWND;
    if !edit.is_null() {
        // SAFETY: Queries exact UTF-16 length of `edit` and reads bounded `len + 1` code units into `buf`.
        unsafe {
            let len = GetWindowTextLengthW(edit);
            if len > 0 {
                let mut buf = vec![0u16; (len as usize) + 2];
                let n = GetWindowTextW(edit, buf.as_mut_ptr(), len + 1);
                if n > 0 {
                    let txt = String::from_utf16_lossy(&buf[..n as usize])
                        .trim()
                        .to_string();
                    if !txt.is_empty()
                        && let Some(shared) = SHARED_STATE.get().cloned()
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
        // SAFETY: `orig_bits` is the non-null `WNDPROC` function pointer returned by `SetWindowLongPtrW(edit, GWLP_WNDPROC, ...)`.
        unsafe {
            let orig: WNDPROC = std::mem::transmute(orig_bits);
            CallWindowProcW(orig, hwnd, msg, wparam, lparam)
        }
    } else {
        // SAFETY: Fallback delegation to User32 `DefWindowProcW`.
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
            // SAFETY: `wparam` is a valid `HDC` supplied by User32 during `WM_CTLCOLOREDIT`.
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
            for atom in [&SPARK_FONT, &SPARK_BG_BRUSH] {
                let obj = atom.swap(0, Ordering::SeqCst) as HGDIOBJ;
                if !obj.is_null() {
                    // SAFETY: Atomically claims sole ownership of cached GDI object and frees it once on destroy.
                    unsafe {
                        let _ = DeleteObject(obj);
                    }
                }
            }
            0
        }
        // SAFETY: Delegates unhandled messages to User32 `DefWindowProcW`.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
