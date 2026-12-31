//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/platform/windows/state_watcher.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Zero-idle-polling Win32 `ReadDirectoryChangesW` non-recursive watcher (`bWatchSubtree = 0`) on `~/.agy-cockpit/hud_state.json` waking the HUD window strictly on state mutations.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{fs, os::windows::ffi::OsStrExt, path, ptr, thread, time}, crate::sse_client, crate::state_types, crate::platform::windows::win32_ffi
//!    - Prohibits: server/**, tokio, axum, webview runtimes
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Align `NotifyBuf` to 4 bytes (`#[repr(C, align(4))]`) per `FILE_NOTIFY_INFORMATION` ABI, pass `bWatchSubtree = 0`, and wrap directory handles in RAII `OwnedHandle`.
//!    - Never:     Never leave directory handles open on thread exit or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `NotifyBuf`, `parse_notify_filenames`, and the background `ReadDirectoryChangesW` watcher thread.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use crate::sse_client::{
    default_hud_state_path, handle_hud_state_reload, prepare_watcher_startup,
};
use crate::state_types::SharedHudState;

use super::win32_ffi::{
    CreateFileW, DWORD, ERROR_NOTIFY_ENUM_DIR, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetLastError, OPEN_EXISTING,
    OwnedHandle, ReadDirectoryChangesW,
};

#[repr(C, align(4))]
struct NotifyBuf([u8; 8192]);

fn parse_notify_filenames(buf: &[u8], returned: usize) -> Vec<String> {
    let mut out = Vec::new();
    let max_len = returned.min(buf.len());
    let mut offset = 0usize;
    while offset + 12 <= max_len {
        let next_offset = u32::from_le_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        let name_byte_len = u32::from_le_bytes([
            buf[offset + 8],
            buf[offset + 9],
            buf[offset + 10],
            buf[offset + 11],
        ]) as usize;
        let name_start = offset + 12;
        if name_start + name_byte_len > max_len {
            break;
        }
        if name_byte_len >= 2 && name_byte_len.is_multiple_of(2) {
            let u16_count = name_byte_len / 2;
            let mut units = Vec::with_capacity(u16_count);
            for i in 0..u16_count {
                units.push(u16::from_le_bytes([
                    buf[name_start + i * 2],
                    buf[name_start + i * 2 + 1],
                ]));
            }
            out.push(String::from_utf16_lossy(&units));
        }
        if next_offset == 0 {
            break;
        }
        offset = match offset.checked_add(next_offset) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    out
}

fn to_wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Watches `~/.agy-cockpit/hud_state.json` via Win32 `ReadDirectoryChangesW` (`0` idle wakeups/hr, zero persistent SSE socket).
pub fn spawn_state_file_watcher(shared: SharedHudState, window_token: usize, handoff: bool) {
    thread::spawn(move || {
        let state_path = default_hud_state_path();
        let watch_dir = state_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let target_fname = state_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hud_state.json")
            .to_ascii_lowercase();

        let mut startup_enable_pending =
            prepare_watcher_startup(&shared, window_token, handoff);

        let notify_mask =
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        let mut buf = NotifyBuf([0u8; 8192]);

        loop {
            if !watch_dir.is_dir() {
                let _ = fs::create_dir_all(&watch_dir);
                thread::sleep(Duration::from_secs(2));
                continue;
            }
            let wide = to_wide_path(&watch_dir);
            // SAFETY: `wide` is a NUL-terminated UTF-16 path; `FILE_FLAG_BACKUP_SEMANTICS` opens the directory handle
            // with full `FILE_SHARE_READ | WRITE | DELETE` sharing, wrapped immediately in RAII `OwnedHandle`.
            let dir_handle = unsafe {
                OwnedHandle::from_raw(CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    null_mut(),
                ))
            };
            let Some(dir_guard) = dir_handle else {
                thread::sleep(Duration::from_secs(2));
                continue;
            };

            loop {
                let mut returned: DWORD = 0;
                // SAFETY: `dir_guard.raw()` is a live directory handle and `buf.0` is 4-byte aligned with exact `len()` capacity.
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        dir_guard.raw(),
                        buf.0.as_mut_ptr().cast(),
                        buf.0.len() as DWORD,
                        0,
                        notify_mask,
                        &mut returned,
                        null_mut(),
                        null(),
                    )
                };
                if ok == 0 {
                    // SAFETY: `GetLastError` reads thread-local Win32 error state immediately after `ReadDirectoryChangesW` returned 0.
                    let err = unsafe { GetLastError() };
                    if err == ERROR_NOTIFY_ENUM_DIR {
                        thread::sleep(Duration::from_millis(15));
                        if handle_hud_state_reload(
                            &shared,
                            window_token,
                            &mut startup_enable_pending,
                        ) {
                            return;
                        }
                        continue;
                    }
                    break;
                }
                let hit = if returned == 0 {
                    true
                } else {
                    parse_notify_filenames(&buf.0, returned as usize)
                        .iter()
                        .any(|n| n.to_ascii_lowercase() == target_fname)
                };
                if hit {
                    thread::sleep(Duration::from_millis(15));
                    if handle_hud_state_reload(&shared, window_token, &mut startup_enable_pending) {
                        return;
                    }
                }
            }

            drop(dir_guard);
            thread::sleep(Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_notify_filenames_decodes_chained_utf16_entries_safely() {
        let mut raw = vec![0u8; 72];
        // Entry 1 at offset 0 -> next_offset 28, name "a.txt" (10 bytes UTF-16LE)
        raw[0..4].copy_from_slice(&28u32.to_le_bytes());
        raw[8..12].copy_from_slice(&10u32.to_le_bytes());
        for (i, ch) in "a.txt".encode_utf16().enumerate() {
            raw[12 + i * 2..14 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        // Entry 2 at offset 28 -> next_offset 0, name "hud_state.json" (28 bytes UTF-16LE)
        raw[28..32].copy_from_slice(&0u32.to_le_bytes());
        raw[36..40].copy_from_slice(&28u32.to_le_bytes());
        for (i, ch) in "hud_state.json".encode_utf16().enumerate() {
            raw[40 + i * 2..42 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        let names = parse_notify_filenames(&raw, 68);
        assert_eq!(names, vec!["a.txt", "hud_state.json"]);
    }
}
