//! Zero-crate Win32 `WS_EX_NOACTIVATE` dark hover tooltip popup for Desktop HUD controls.

use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::todo_drawer::HudAction;
use crate::win32_ffi::*;

static TIP_HWND: AtomicUsize = AtomicUsize::new(0);
static TIP_FONT: AtomicUsize = AtomicUsize::new(0);
static TIP_BG_BRUSH: AtomicUsize = AtomicUsize::new(0);
static TIP_BORDER_PEN: AtomicUsize = AtomicUsize::new(0);
static TIP_TEXT: Mutex<String> = Mutex::new(String::new());
static TIP_DPI: AtomicUsize = AtomicUsize::new(96);

/// Single source of truth mapping HUD hit-box actions to concise hover hints.
pub fn tooltip_for_action(act: &HudAction) -> &'static str {
    match act {
        HudAction::ToggleMiniBar => "Collapse / expand HUD compact pill",
        HudAction::OpenHudMenu => "Settings, monitor placement & Quit HUD (or right-click bar)",
        HudAction::ClearFocus => "Clear pinned North-Star Focus",
        HudAction::ToggleTodoDrawer => "Focus Queue (TODOS.md)",
        HudAction::ToggleActiveChatsDrawer => "Active chats & Main Project priority",
        HudAction::OpenWaitingChats => "Chats waiting on your answer — auto-clears when you reply",
        HudAction::OpenUnreadChats => "Unread chats — clears automatically when read in Antigravity",
        HudAction::ToggleBurn10mDrawer => "10-minute token burn & subagent tree",
        HudAction::OpenSpark => "Quick-add a todo to TODOS.md (Enter saves)",
        HudAction::ToggleAskExpand => "Click to expand / collapse details",
        HudAction::ResolveAsk(_, "a", true) => "Close & archive eligible idle chats (1-chat floor safe)",
        HudAction::ResolveAsk(_, "b", true) => "Snooze close-triage prompt for 4 hours",
        HudAction::ResolveAsk(_, "a", false) => "Choose Option A and resume agent",
        HudAction::ResolveAsk(_, "b", false) => "Choose Option B and resume agent",
        HudAction::ResolveAsk(_, "park", false) => "Park ask in Attention Radar for later",
        HudAction::ResolveAsk(_, "dismiss", false) => "Dismiss parked ask",
        HudAction::ResolveAsk(_, _, _) => "Respond to ask card",
        HudAction::ToggleTriageItem(_) => "Include / exclude thread from batch close",
        HudAction::CloseSelectedTriage(_) => "Close & archive checked threads",
        HudAction::ToggleTodoItem(_) => "Toggle checkbox (synced <2ms to TODOS.md)",
        HudAction::CopyTodoText(_) => "Click to copy todo text to clipboard",
        HudAction::PromoteTodoItem(_) => "Toggle Top 3 Focus priority",
        HudAction::DropTodoItem(_) => "Drop todo item",
        HudAction::ClearDoneTodos => "Clear completed items (2-click confirm)",
        HudAction::LockFocusTodo(_, _) => "Lock as North-Star Focus Anchor",
        HudAction::SelectActiveChat(_) => "Select / highlight chat row",
        HudAction::ToggleActiveChatChildren(_) => "Show / hide running child subagents",
        HudAction::ToggleActiveWindowDropdown => "Switch Active Chats window (10m / 1h / 4h)",
        HudAction::SetActiveChatsWindow(_) => "Set Active Chats display window",
        HudAction::SetTodoFilter(_) => "Filter todo list",
        HudAction::CloseDrawer => "Close drawer",
        HudAction::ScrollActiveChats(_) | HudAction::ScrollTodos(_) => "Scroll rows",
    }
}

pub fn init_tooltip_window(hinstance: HINSTANCE) {
    unsafe {
        let brush = CreateSolidBrush(rgb(15, 23, 42));
        let pen = CreatePen(PS_SOLID, 1, rgb(56, 189, 248));
        TIP_BG_BRUSH.store(brush as usize, Ordering::SeqCst);
        TIP_BORDER_PEN.store(pen as usize, Ordering::SeqCst);

        let cls = to_wide("AgyCockpitHudTooltipClass");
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
            to_wide("").as_ptr(),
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
            (&pref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        TIP_HWND.store(hwnd as usize, Ordering::SeqCst);
    }
}

pub fn show_tooltip_at(anchor_screen_x: i32, anchor_bottom_y: i32, anchor_top_y: i32, dpi: u32, text: &str) {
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
                DeleteObject(old);
            }
            font = new_font;
        }
        let mut ps_rc = RECT { left: 0, top: 0, right: scale(360), bottom: scale(28) };
        let hdc = CreateCompatibleDC(null_mut());
        let old_f = SelectObject(hdc, font as HGDIOBJ);
        let wide = to_wide(text);
        DrawTextW(hdc, wide.as_ptr(), (wide.len().saturating_sub(1)) as i32, &mut ps_rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(hdc, old_f);
        DeleteDC(hdc);

        let pad_x = scale(9);
        let pad_y = scale(5);
        let tw = (ps_rc.right - ps_rc.left) + pad_x * 2;
        let th = (ps_rc.bottom - ps_rc.top) + pad_y * 2;
        let gap = scale(6);

        let mut tx = anchor_screen_x - tw / 2;
        let mut ty = anchor_bottom_y + gap;
        let probe = RECT { left: anchor_screen_x, top: anchor_top_y, right: anchor_screen_x + 1, bottom: anchor_bottom_y + 1 };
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
        SetWindowPos(hwnd, HWND_TOPMOST, tx, ty, tw, th, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(hwnd, null(), 1);
    }
}

pub fn hide_tooltip() {
    let hwnd = TIP_HWND.load(Ordering::SeqCst) as HWND;
    if !hwnd.is_null() {
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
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
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                GetClientRect(hwnd, &mut rc);
                let bg = TIP_BG_BRUSH.load(Ordering::SeqCst) as HBRUSH;
                let pen = TIP_BORDER_PEN.load(Ordering::SeqCst) as HPEN;
                let old_br = SelectObject(hdc, bg as HGDIOBJ);
                let old_pn = SelectObject(hdc, pen as HGDIOBJ);
                Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
                SelectObject(hdc, old_br);
                SelectObject(hdc, old_pn);

                let font = TIP_FONT.load(Ordering::SeqCst) as HGDIOBJ;
                let old_f = if !font.is_null() { SelectObject(hdc, font) } else { null_mut() };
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
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_DESTROY => {
            for atom in [&TIP_FONT, &TIP_BG_BRUSH, &TIP_BORDER_PEN] {
                let obj = atom.swap(0, Ordering::SeqCst) as HGDIOBJ;
                if !obj.is_null() {
                    unsafe { DeleteObject(obj); }
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
