//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/platform/windows.rs
//!
//! 1. RESPONSIBILITY:
//!    - Win32 platform backend for `agy-cockpit-server`: `ReadDirectoryChangesW` directory watcher, `BCryptGenRandom` token entropy, `OpenMutexW` HUD liveness probe, and `CREATE_NO_WINDOW` child flags.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: All Windows `kernel32` / `bcrypt` FFI bindings, RAII `WinHandle` cleanup, and `CommandExt::creation_flags` helpers.
//!    - Excludes: Portable watcher filtering/debouncing (`fs_watcher.rs`) and POSIX permission helpers (`platform/portable.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Every `unsafe` block carries an explicit `// SAFETY:` proof and wraps raw `HANDLE`s in RAII `WinHandle` (`Drop` calls `CloseHandle`).
//!    - Keep `NotifyBuf` 4-byte aligned (`#[repr(C, align(4))]`) per `FILE_NOTIFY_INFORMATION` ABI requirements.
//! 4. DATA & MUTABILITY:
//!    - Stack-local `16 KiB` aligned notification buffer per watcher thread; zero shared mutable globals.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified on Windows via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `cargo test -p agy-cockpit-server`.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::Duration;

use super::parse_notify_filenames;

#[allow(clippy::upper_case_acronyms)]
type HANDLE = *mut c_void;
#[allow(clippy::upper_case_acronyms)]
type BOOL = i32;
#[allow(clippy::upper_case_acronyms)]
type DWORD = u32;

const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;
const FILE_LIST_DIRECTORY: DWORD = 0x0001;
const FILE_SHARE_READ: DWORD = 0x0001;
const FILE_SHARE_WRITE: DWORD = 0x0002;
const FILE_SHARE_DELETE: DWORD = 0x0004;
const OPEN_EXISTING: DWORD = 3;
const FILE_FLAG_BACKUP_SEMANTICS: DWORD = 0x0200_0000;
const FILE_NOTIFY_CHANGE_FILE_NAME: DWORD = 0x0000_0001;
const FILE_NOTIFY_CHANGE_DIR_NAME: DWORD = 0x0000_0002;
const FILE_NOTIFY_CHANGE_SIZE: DWORD = 0x0000_0008;
const FILE_NOTIFY_CHANGE_LAST_WRITE: DWORD = 0x0000_0010;
const ERROR_NOTIFY_ENUM_DIR: DWORD = 1022;
const SYNCHRONIZE: DWORD = 0x0010_0000;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

#[repr(C, align(4))]
struct NotifyBuf([u8; 16384]);

// SAFETY: Standard Win32 `system` ABI imports from `kernel32.dll` and `bcrypt.dll` with exact C signatures.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: DWORD,
        dwShareMode: DWORD,
        lpSecurityAttributes: *const c_void,
        dwCreationDisposition: DWORD,
        dwFlagsAndAttributes: DWORD,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    fn ReadDirectoryChangesW(
        hDirectory: HANDLE,
        lpBuffer: *mut c_void,
        nBufferLength: DWORD,
        bWatchSubtree: BOOL,
        dwNotifyFilter: DWORD,
        lpBytesReturned: *mut DWORD,
        lpOverlapped: *mut c_void,
        lpCompletionRoutine: *const c_void,
    ) -> BOOL;
    fn OpenMutexW(dwDesiredAccess: DWORD, bInheritHandle: BOOL, lpName: *const u16) -> HANDLE;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
    fn GetLastError() -> DWORD;
}

// SAFETY: Standard Win32 `BCryptGenRandom` import from `bcrypt.dll`.
#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

/// RAII wrapper guaranteeing `CloseHandle` executes on scope exit, early return, or unwind.
struct WinHandle(HANDLE);

impl WinHandle {
    fn new(raw: HANDLE) -> Option<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn as_raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` was validated non-null and not `INVALID_HANDLE_VALUE` on construction and is owned uniquely by `WinHandle`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn to_wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn fill_os_random(bytes: &mut [u8]) -> bool {
    let Ok(len) = u32::try_from(bytes.len()) else {
        return false;
    };
    // SAFETY: `bytes.as_mut_ptr()` is valid for `len` writable bytes for the duration of the synchronous `BCryptGenRandom` call.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    status == 0
}

pub fn is_hud_mutex_alive() -> bool {
    let wide: Vec<u16> = "Local\\AgyCockpitMonitor2HudSingleton"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is NUL-terminated UTF-16; any returned handle is immediately wrapped in `WinHandle` and closed on drop.
    let raw = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr()) };
    WinHandle::new(raw).is_some()
}

pub fn set_owner_only_dir(_path: &Path) {}

pub fn set_owner_only_file(_path: &Path) {}

pub fn configure_no_window_command(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

pub fn configure_detached_command(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
}

/// Blocks in the NT kernel on `ReadDirectoryChangesW` (`0%` idle CPU), invoking `on_hit(Some(&matched))`
/// on relevant changes or `on_hit(None)` on kernel notify buffer overflow (`ERROR_NOTIFY_ENUM_DIR`).
pub fn watch_directory_loop<F, G>(dir: &Path, watch_subtree: bool, matches: F, on_hit: G)
where
    F: Fn(&str) -> bool,
    G: Fn(Option<&[String]>) -> bool,
{
    let notify_mask = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let mut buf = NotifyBuf([0u8; 16384]);

    loop {
        if !dir.is_dir() {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        let wide = to_wide_path(dir);
        // SAFETY: `wide` is a NUL-terminated UTF-16 path; `FILE_FLAG_BACKUP_SEMANTICS` opens the directory handle synchronously.
        let raw_handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        let Some(handle) = WinHandle::new(raw_handle) else {
            std::thread::sleep(Duration::from_secs(3));
            continue;
        };

        loop {
            let mut returned: DWORD = 0;
            // SAFETY: `handle.as_raw()` is an open directory handle, `buf` is 4-byte aligned and valid for `16384` writable bytes, and `lpOverlapped` is null (synchronous blocking mode).
            let ok = unsafe {
                ReadDirectoryChangesW(
                    handle.as_raw(),
                    buf.0.as_mut_ptr().cast(),
                    buf.0.len() as DWORD,
                    i32::from(watch_subtree),
                    notify_mask,
                    &mut returned,
                    null_mut(),
                    null(),
                )
            };
            if ok == 0 {
                // SAFETY: `GetLastError` reads thread-local Win32 error state immediately after `ReadDirectoryChangesW` returned `0`.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOTIFY_ENUM_DIR {
                    if !on_hit(None) {
                        return;
                    }
                    continue;
                }
                break;
            }
            if returned == 0 {
                if !on_hit(None) {
                    return;
                }
                continue;
            }
            let matched_names: Vec<String> = parse_notify_filenames(&buf.0, returned as usize)
                .into_iter()
                .filter(|n| matches(n))
                .collect();
            if !matched_names.is_empty() && !on_hit(Some(&matched_names)) {
                return;
            }
        }

        drop(handle);
        std::thread::sleep(Duration::from_secs(2));
    }
}
