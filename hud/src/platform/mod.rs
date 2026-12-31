//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/mod.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   `std::sys`-style cross-OS HUD platform facade dispatching window creation, `0 Hz` idle vector rendering, non-activating event loops, and `hud_state.json` file-change watchers to OS backends.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    crate::platform::windows (on `cfg(windows)`), portable `cfg(not(windows))` entry facade for macOS `NSPanel` and Linux X11/Wayland
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Isolate all OS FFI and `unsafe` code behind `platform/{windows,macos,linux}` while preserving identical function signatures (`run_hud_app`, `notify_hud_refresh`, `notify_hud_quit`, `notify_hud_hotswap`, `spawn_state_file_watcher`).
//!    - Never:     Never leak Win32 `HWND` pointers or `windows` crate types across the `platform` facade boundary into portable core modules.
//! 4. DATA & MUTABILITY:
//!    - Owns:      Target-conditional platform module routing (`usize` opaque window tokens across threads).
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub use self::windows::{
    notify_hud_hotswap, notify_hud_quit, notify_hud_refresh, run_hud_app,
    spawn_state_file_watcher,
};

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "macos")]
pub use self::macos::{
    notify_hud_hotswap, notify_hud_quit, notify_hud_refresh, run_hud_app,
    spawn_state_file_watcher,
};

#[cfg(not(any(windows, target_os = "macos")))]
mod non_windows {
    use std::fs;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, UNIX_EPOCH};

    use crate::ask_card_paint::AskCardUiState;
    use crate::bar_paint::paint_hud_frame;
    use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};
    use crate::hotswap::ShadowWatchRuntime;
    use crate::hud_actions::{TodoDrawerState, tooltip_for_action};
    use crate::layout::{BAR_WIDTH, COLLAPSED_HEIGHT, DEFAULT_PASSIVE_INTERVAL, RefreshGate};
    use crate::sse_client::{
         default_hud_state_path, handle_hud_state_reload, prepare_watcher_startup,
        refresh_snapshot_into,
    };
    use crate::state_types::{HudRuntimeState, SharedHudState};

    struct HeadlessNullPainter;

    impl HudPainter for HeadlessNullPainter {
        fn fill_rect(&self, _rc: Rect, _color: Rgba) {}
        fn fill_rounded_rect(&self, _rc: Rect, _radius: f32, _color: Rgba) {}
        fn stroke_rounded_rect(&self, _rc: Rect, _radius: f32, _color: Rgba, _stroke_w: f32) {}
        fn fill_ellipse(&self, _cx: f32, _cy: f32, _rx: f32, _ry: f32, _color: Rgba) {}
        fn draw_line(&self, _x1: f32, _y1: f32, _x2: f32, _y2: f32, _color: Rgba, _width: f32) {}
        fn draw_text(
            &self,
            _rc: Rect,
            _text: &str,
            _style: TextStyle,
            _color: Rgba,
            _align: TextAlign,
            _valign: TextVAlign,
            _wrap: bool,
            _ellipsis: bool,
        ) {
        }
    }

    /// Entry point seam ready for macOS `NSPanel` (`NSWindowStyleMaskNonactivatingPanel`)
    /// and Linux X11 (`_NET_WM_WINDOW_TYPE_DOCK`) / Wayland (`zwlr_layer_shell_v1`).
    pub fn run_hud_app(handoff: bool, _shadow_rt: Option<ShadowWatchRuntime>) {
        let lock_path = default_hud_state_path()
            .parent()
            .map(|p| p.join("hud.lock"))
            .unwrap_or_else(|| std::path::PathBuf::from("hud.lock"));
        let _singleton_lock = super::acquire_hud_singleton_lock(&lock_path);
        let shared: SharedHudState = Arc::new(Mutex::new(HudRuntimeState::default()));
        let _ = refresh_snapshot_into(&shared);
        let mut gate = RefreshGate::new(DEFAULT_PASSIVE_INTERVAL);
        gate.mark_dirty();
        if let Ok(st) = shared.lock() {
            let hits = paint_hud_frame(
                &HeadlessNullPainter,
                Rect {
                    left: 0,
                    top: 0,
                    right: BAR_WIDTH,
                    bottom: COLLAPSED_HEIGHT,
                },
                &st,
                false,
                TodoDrawerState::default(),
                None,
                &[],
                &AskCardUiState::default(),
                None,
            );
            if let Some(first) = hits.first() {
                let _ = tooltip_for_action(&first.action);
            }
        }
        let _ = handoff;
        eprintln!(
            "agy-hud: native non-activating overlay backend for `{}` (NSPanel / X11-Wayland layer-shell) is pending next platform slice.",
            std::env::consts::OS
        );
    }

    pub fn notify_hud_refresh(_window_token: usize) {}

    pub fn notify_hud_quit(_window_token: usize) {}

    pub fn notify_hud_hotswap(_window_token: usize) {}

    pub fn spawn_state_file_watcher(shared: SharedHudState, window_token: usize, handoff: bool) {
        thread::spawn(move || {
            let state_path = default_hud_state_path();
            let mut startup_enable_pending =
                prepare_watcher_startup(&shared, window_token, handoff);
            let mut last_sig: Option<(u64, u128)> = None;
            loop {
                thread::sleep(Duration::from_millis(500));
                let sig = fs::metadata(&state_path).ok().map(|m| {
                    let ns = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    (m.len(), ns)
                });
                if sig.is_some() && sig != last_sig {
                    last_sig = sig;
                    if handle_hud_state_reload(&shared, window_token, &mut startup_enable_pending) {
                        return;
                    }
                }
            }
        });
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub use self::non_windows::{
    notify_hud_hotswap, notify_hud_quit, notify_hud_refresh, run_hud_app,
    spawn_state_file_watcher,
};

/// Zero-unsafe kernel advisory singleton lock (`~/.agy-cockpit/hud.lock`) shared by macOS/Linux
/// HUD backends and probed by `agy-cockpit-server`'s `platform::portable::is_hud_mutex_alive`.
#[cfg(any(not(windows), test))]
pub(crate) fn acquire_hud_singleton_lock(path: &std::path::Path) -> Option<std::fs::File> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::acquire_hud_singleton_lock;
    use std::{env, fs};

    #[test]
    fn singleton_lock_blocks_second_holder_until_dropped() {
        let path = env::temp_dir().join(format!("agy_hud_lock_{}.lock", std::process::id()));
        let _ = fs::remove_file(&path);

        let guard = acquire_hud_singleton_lock(&path).expect("first lock should succeed");
        assert!(
            acquire_hud_singleton_lock(&path).is_none(),
            "second concurrent lock must fail with WouldBlock"
        );
        drop(guard);

        let reacquired =
            acquire_hud_singleton_lock(&path).expect("lock should succeed after drop");
        drop(reacquired);
        let _ = fs::remove_file(&path);
    }
}
