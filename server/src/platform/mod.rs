//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/platform/mod.rs
//!
//! 1. RESPONSIBILITY:
//!    - Unified `std::sys`-style OS facade isolating filesystem directory watchers, CSPRNG entropy, HUD singleton probes, POSIX file-mode hardening, and background process spawn flags.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: Target-conditional dispatch between `platform::windows` and `platform::portable`, plus bounds-checked `FILE_NOTIFY_INFORMATION` UTF-16 entry parsing.
//!    - Excludes: High-level watcher debounce routing (`fs_watcher.rs`) and `CockpitStore` state (`store.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Keep all `unsafe` OS FFI strictly inside `platform::windows` (zero `unsafe` in portable server modules).
//!    - Bounds-check every `NextEntryOffset` and `FileNameLength` field before slicing `FILE_NOTIFY_INFORMATION` buffers.
//! 4. DATA & MUTABILITY:
//!    - Stateless OS facade functions; owns no global mutable state.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `parse_notify_filenames` chained-buffer unit tests.

#[cfg(windows)]
pub mod windows;

#[cfg(not(windows))]
pub mod portable;

#[cfg(windows)]
pub use windows::{
    configure_detached_command, configure_no_window_command, fill_os_random, is_hud_mutex_alive,
    set_owner_only_dir, set_owner_only_file, watch_directory_loop,
};

#[cfg(not(windows))]
pub use portable::{
    configure_detached_command, configure_no_window_command, fill_os_random, is_hud_mutex_alive,
    set_owner_only_dir, set_owner_only_file, watch_directory_loop,
};

/// Zero-unsafe kernel advisory lock probe (`File::try_lock`) used on macOS/Linux to detect whether
/// `agy-hud` currently holds `~/.agy-cockpit/hud.lock`.
#[cfg(any(not(windows), test))]
pub(crate) fn is_lockfile_held(path: &std::path::Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

/// Bounds-checked UTF-16 filename decoder for Win32 `FILE_NOTIFY_INFORMATION` buffers.
#[cfg(any(windows, test))]
pub(crate) fn parse_notify_filenames(buf: &[u8], returned: usize) -> Vec<String> {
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
                let b0 = buf[name_start + i * 2];
                let b1 = buf[name_start + i * 2 + 1];
                units.push(u16::from_le_bytes([b0, b1]));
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

#[cfg(test)]
mod tests {
    use super::{is_lockfile_held, parse_notify_filenames};
    use std::{env, fs};

    #[test]
    fn is_lockfile_held_detects_exclusive_kernel_lock() {
        let path = env::temp_dir().join(format!("agy_srv_lock_{}.lock", std::process::id()));
        let _ = fs::remove_file(&path);
        assert!(!is_lockfile_held(&path));

        let holder = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .expect("open lockfile");
        holder.try_lock().expect("acquire exclusive lock");
        assert!(is_lockfile_held(&path));

        drop(holder);
        assert!(!is_lockfile_held(&path));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn parse_notify_filenames_decodes_chained_entries_safely() {
        let name1: Vec<u16> = "SIDETRACKS.md".encode_utf16().collect();
        let name2: Vec<u16> = "TODOS.md".encode_utf16().collect();
        let e1_len = 12 + name1.len() * 2;
        let e1_padded = (e1_len + 3) & !3;
        let mut buf = vec![0u8; e1_padded + 12 + name2.len() * 2];

        buf[0..4].copy_from_slice(&(e1_padded as u32).to_le_bytes());
        buf[8..12].copy_from_slice(&((name1.len() * 2) as u32).to_le_bytes());
        for (i, u) in name1.iter().enumerate() {
            buf[12 + i * 2..14 + i * 2].copy_from_slice(&u.to_le_bytes());
        }

        buf[e1_padded..e1_padded + 4].copy_from_slice(&0u32.to_le_bytes());
        buf[e1_padded + 8..e1_padded + 12]
            .copy_from_slice(&((name2.len() * 2) as u32).to_le_bytes());
        for (i, u) in name2.iter().enumerate() {
            buf[e1_padded + 12 + i * 2..e1_padded + 14 + i * 2].copy_from_slice(&u.to_le_bytes());
        }

        let names = parse_notify_filenames(&buf, buf.len());
        assert_eq!(names, vec!["SIDETRACKS.md", "TODOS.md"]);
    }
}
