//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/platform/portable.rs
//!
//! 1. RESPONSIBILITY:
//!    - Zero-crate non-Windows (`macOS` / `Linux`) platform facade providing snapshot-diff directory watching, `/dev/urandom` entropy, and `0700`/`0600` owner-only permissions.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `#[cfg(not(windows))]` implementations of `watch_directory_loop`, `fill_os_random`, `is_hud_mutex_alive`, `set_owner_only_*`, and `configure_*_command`.
//!    - Excludes: Win32 `ReadDirectoryChangesW` FFI (`platform/windows.rs`) and higher-level watcher signal routing (`fs_watcher.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Zero `unsafe` blocks and zero external crates; ready for native FSEvents/`inotify` drop-in replacement behind the same function signature.
//!    - Never spin in a tight loop (sleeps `1.5 s` between lightweight `(len, mtime_ns)` metadata passes).
//! 4. DATA & MUTABILITY:
//!    - Thread-local `HashMap<String, (u64, u128)>` metadata snapshot per watched root.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and cross-platform type checking.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

pub fn fill_os_random(bytes: &mut [u8]) -> bool {
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = fs::File::open("/dev/urandom")
            && f.read_exact(bytes).is_ok()
        {
            return true;
        }
    }
    let _ = bytes;
    false
}

fn hud_lock_path() -> PathBuf {
    let base = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(".agy-cockpit").join("hud.lock")
}

pub fn is_hud_mutex_alive() -> bool {
    super::is_lockfile_held(&hud_lock_path())
}

pub fn set_owner_only_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub fn set_owner_only_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub fn configure_no_window_command(_cmd: &mut Command) {}

pub fn configure_detached_command(_cmd: &mut Command) {}

fn scan_matching_entries<F>(
    root: &Path,
    cur: &Path,
    watch_subtree: bool,
    matches: &F,
    out: &mut HashMap<String, (u64, u128)>,
) where
    F: Fn(&str) -> bool,
{
    let Ok(entries) = fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if watch_subtree {
                scan_matching_entries(root, &path, true, matches, out);
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().into_owned();
        if !matches(&rel_str) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        out.insert(rel_str, (meta.len(), mtime_ns));
    }
}

/// Portable `(len, mtime_ns)` snapshot-diff directory poller (`1.5 s` cadence) for macOS/Linux builds.
pub fn watch_directory_loop<F, G>(dir: &Path, watch_subtree: bool, matches: F, on_hit: G)
where
    F: Fn(&str) -> bool,
    G: Fn(Option<&[String]>) -> bool,
{
    let mut prev: Option<HashMap<String, (u64, u128)>> = None;
    loop {
        if !dir.is_dir() {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        let mut next = HashMap::new();
        scan_matching_entries(dir, dir, watch_subtree, &matches, &mut next);
        if let Some(old) = &prev {
            let mut changed = Vec::new();
            for (rel, sig) in &next {
                if old.get(rel) != Some(sig) {
                    changed.push(rel.clone());
                }
            }
            for rel in old.keys() {
                if !next.contains_key(rel) {
                    changed.push(rel.clone());
                }
            }
            if !changed.is_empty() && !on_hit(Some(&changed)) {
                return;
            }
        }
        prev = Some(next);
        std::thread::sleep(Duration::from_millis(1500));
    }
}
