//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/hotswap.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Shadow-binary runner (`~/.agy-cockpit/bin/agy-hud[.exe]`) and lock-free `target/` rebuild watcher enabling `LNK1104`-free `cargo` builds and seamless HUD hot-respawn.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{env, fs, io, path, process, sync, thread, time}, crate::platform
//!    - Prohibits: windows crate, raw Win32 FFI, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Stage and run from `~/.agy-cockpit/bin/`, retire locked binaries via `.old` rename, and require 2 settled `(len, mtime)` ticks plus a distinct 64-bit FNV-1a hash before signalling hotswap.
//!    - Never:     Never leave `target/release/` or `target/debug/` locked by the long-lived HUD process, and never use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `BootstrapMode`, `ShadowWatchRuntime`, `StagedRebuild`, and `~/.agy-cockpit/bin/agy-hud[.exe].watch` breadcrumb.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const HUD_BIN_NAME: &str = if cfg!(windows) {
    "agy-hud.exe"
} else {
    "agy-hud"
};

#[derive(Debug)]
pub enum BootstrapMode {
    ExitImmediately,
    RunHere(Option<ShadowWatchRuntime>),
}

#[derive(Debug, Clone)]
pub struct ShadowWatchRuntime {
    pub shadow_dir: PathBuf,
    pub running_hash: u64,
    pub boot_ceiling_ns: u128,
    pub watch_candidates: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct StagedRebuild {
    pub staged_exe: PathBuf,
    pub source_exe: PathBuf,
}

pub fn agy_cockpit_bin_dir() -> PathBuf {
    let base = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join(".agy-cockpit").join("bin");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn norm_path_key(p: &Path) -> String {
    let raw = p.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    stripped.to_ascii_lowercase()
}

pub fn is_in_dir(file_path: &Path, dir: &Path) -> bool {
    let Some(parent) = file_path.parent() else {
        return false;
    };
    if let (Ok(cp), Ok(cd)) = (fs::canonicalize(parent), fs::canonicalize(dir)) {
        return cp == cd;
    }
    norm_path_key(parent).trim_end_matches('/') == norm_path_key(dir).trim_end_matches('/')
}

fn file_len_and_mtime_ns(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime_ns))
}

fn compute_binary_hash(path: &Path) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let mut buf = [0u8; 65_536];
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut total = 0usize;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total += n;
        for &b in &buf[..n] {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    if total == 0 { None } else { Some(hash) }
}

pub fn cleanup_stale_shadow_files(shadow_dir: &Path) {
    let current_key = env::current_exe().ok().map(|p| norm_path_key(&p));
    let exe_suffix = env::consts::EXE_SUFFIX;
    let stem_prefix = format!("{}-", HUD_BIN_NAME.trim_end_matches(".exe")).to_ascii_lowercase();
    let Ok(entries) = fs::read_dir(shadow_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if current_key
            .as_deref()
            .is_some_and(|cur| norm_path_key(&path) == cur)
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let is_fallback = name.starts_with(&stem_prefix)
            && if exe_suffix.is_empty() {
                name[stem_prefix.len()..]
                    .chars()
                    .all(|c| c.is_ascii_digit())
                    && name.len() > stem_prefix.len()
            } else {
                name.ends_with(exe_suffix)
            };
        if (name.starts_with("agy-hud")
            && (name.ends_with(".old.exe") || name.ends_with(".old") || is_fallback))
            || (name.starts_with(".agy-hud") && name.ends_with(".tmp"))
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn now_epoch_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn stage_to_shadow(src: &Path, shadow_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(shadow_dir).map_err(|e| format!("create shadow dir: {e}"))?;
    cleanup_stale_shadow_files(shadow_dir);

    let dest = shadow_dir.join(HUD_BIN_NAME);
    if is_in_dir(src, shadow_dir) && norm_path_key(src) == norm_path_key(&dest) {
        return Ok(dest);
    }
    let src_len = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    if src_len == 0 {
        return Err(format!("source binary missing or empty: {}", src.display()));
    }
    if let Ok(dest_meta) = fs::metadata(&dest)
        && dest_meta.is_file()
        && dest_meta.len() == src_len
        && let (Some(sh), Some(dh)) = (compute_binary_hash(src), compute_binary_hash(&dest))
        && sh == dh
    {
        return Ok(dest);
    }

    let pid = std::process::id();
    let ts = now_epoch_ms();
    let tmp = shadow_dir.join(format!(".{HUD_BIN_NAME}.{pid}.{ts}.tmp"));
    fs::copy(src, &tmp).map_err(|e| format!("copy hud to shadow tmp: {e}"))?;

    let exe_suffix = env::consts::EXE_SUFFIX;
    if dest.exists() && fs::remove_file(&dest).is_err() {
        let retired = shadow_dir.join(format!("{HUD_BIN_NAME}.{pid}.{ts}.old{exe_suffix}"));
        let _ = fs::rename(&dest, &retired);
    }
    if fs::rename(&tmp, &dest).is_ok() {
        return Ok(dest);
    }
    let stem = HUD_BIN_NAME.trim_end_matches(".exe");
    let fallback = shadow_dir.join(format!("{stem}-{ts}{exe_suffix}"));
    if let Err(e) = fs::rename(&tmp, &fallback) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename hud fallback: {e}"));
    }
    Ok(fallback)
}

fn watch_breadcrumb_path(shadow_dir: &Path) -> PathBuf {
    shadow_dir.join(format!("{HUD_BIN_NAME}.watch"))
}

fn save_watch_breadcrumb(shadow_dir: &Path, target_exe: &Path) {
    let _ = fs::write(
        watch_breadcrumb_path(shadow_dir),
        target_exe.to_string_lossy().as_bytes(),
    );
}

fn read_watch_breadcrumb(shadow_dir: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(watch_breadcrumb_path(shadow_dir)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn push_candidate(out: &mut Vec<PathBuf>, shadow_dir: &Path, candidate: PathBuf) {
    if is_in_dir(&candidate, shadow_dir) {
        return;
    }
    let key = norm_path_key(&candidate);
    if !out.iter().any(|p| norm_path_key(p) == key) {
        out.push(candidate);
    }
}

fn collect_watch_candidates(explicit_watch: Option<&Path>, shadow_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(exp) = explicit_watch {
        push_candidate(&mut out, shadow_dir, exp.to_path_buf());
    }
    if let Some(saved) = read_watch_breadcrumb(shadow_dir) {
        push_candidate(&mut out, shadow_dir, saved);
    }
    if let Some(rt_target) = env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        push_candidate(
            &mut out,
            shadow_dir,
            rt_target.join("release").join(HUD_BIN_NAME),
        );
        push_candidate(
            &mut out,
            shadow_dir,
            rt_target.join("debug").join(HUD_BIN_NAME),
        );
    }
    if let Some(ct_target) = option_env!("CARGO_TARGET_DIR").map(PathBuf::from) {
        push_candidate(
            &mut out,
            shadow_dir,
            ct_target.join("release").join(HUD_BIN_NAME),
        );
        push_candidate(
            &mut out,
            shadow_dir,
            ct_target.join("debug").join(HUD_BIN_NAME),
        );
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent() {
        push_candidate(
            &mut out,
            shadow_dir,
            repo_root.join("target").join("release").join(HUD_BIN_NAME),
        );
        push_candidate(
            &mut out,
            shadow_dir,
            repo_root.join("target").join("debug").join(HUD_BIN_NAME),
        );
    }
    out
}

fn newest_existing_candidate(candidates: &[PathBuf]) -> Option<(PathBuf, u128)> {
    candidates
        .iter()
        .filter_map(|p| file_len_and_mtime_ns(p).map(|(_, m)| (p.clone(), m)))
        .max_by_key(|(_, m)| *m)
}

pub fn spawn_shadow_hud(
    staged_exe: &Path,
    watch_source: Option<&Path>,
    handoff: bool,
) -> Result<(), String> {
    let mut args = Vec::new();
    if handoff {
        args.push("--hotswap-handoff".to_string());
    }
    if let Some(src) = watch_source {
        args.push("--watch-bin".to_string());
        args.push(src.to_string_lossy().into_owned());
    }
    let mut cmd = Command::new(staged_exe);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("spawn shadow hud {}: {e}", staged_exe.display()))
}

pub fn prepare_process(
    no_shadow: bool,
    explicit_watch: Option<&Path>,
    handoff: bool,
) -> BootstrapMode {
    if no_shadow {
        return BootstrapMode::RunHere(None);
    }
    let Ok(current_exe) = env::current_exe() else {
        return BootstrapMode::RunHere(None);
    };
    let shadow_dir = agy_cockpit_bin_dir();

    if !is_in_dir(&current_exe, &shadow_dir) {
        save_watch_breadcrumb(&shadow_dir, &current_exe);
        if let Ok(staged) = stage_to_shadow(&current_exe, &shadow_dir)
            && spawn_shadow_hud(&staged, Some(&current_exe), handoff).is_ok()
        {
            return BootstrapMode::ExitImmediately;
        }
        return BootstrapMode::RunHere(None);
    }

    cleanup_stale_shadow_files(&shadow_dir);
    let watch_candidates = collect_watch_candidates(explicit_watch, &shadow_dir);
    let running_hash = compute_binary_hash(&current_exe).unwrap_or(0);
    let self_mtime_ns = file_len_and_mtime_ns(&current_exe)
        .map(|(_, m)| m)
        .unwrap_or(0);

    if !handoff
        && let Some((newest_src, newest_mtime)) = newest_existing_candidate(&watch_candidates)
        && newest_mtime > self_mtime_ns
        && let Some(nh) = compute_binary_hash(&newest_src)
        && nh != running_hash
        && let Ok(staged) = stage_to_shadow(&newest_src, &shadow_dir)
        && spawn_shadow_hud(&staged, Some(&newest_src), true).is_ok()
    {
        return BootstrapMode::ExitImmediately;
    }

    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let max_existing = newest_existing_candidate(&watch_candidates)
        .map(|(_, m)| m)
        .unwrap_or(0);
    let boot_ceiling_ns = now_ns.max(max_existing).max(self_mtime_ns);

    BootstrapMode::RunHere(Some(ShadowWatchRuntime {
        shadow_dir,
        running_hash,
        boot_ceiling_ns,
        watch_candidates,
    }))
}

/// Polls watched `target/` `agy-hud[.exe]` every 900 ms and triggers platform hotswap when a new build settles.
pub fn spawn_rebuild_watcher(
    rt: ShadowWatchRuntime,
    window_token: usize,
    pending_slot: Arc<Mutex<Option<StagedRebuild>>>,
) {
    thread::spawn(move || {
        let mut pending: Option<(PathBuf, u64, u128)> = None;
        let mut high_water_ns = rt.boot_ceiling_ns;

        loop {
            thread::sleep(Duration::from_millis(900));
            let freshest = rt
                .watch_candidates
                .iter()
                .filter_map(|p| file_len_and_mtime_ns(p).map(|(len, m)| (p.clone(), len, m)))
                .filter(|(_, _, m)| *m > high_water_ns)
                .max_by_key(|(_, _, m)| *m);

            let Some((cand_path, len, mtime_ns)) = freshest else {
                pending = None;
                continue;
            };

            let is_settled = pending
                .as_ref()
                .is_some_and(|(p, pl, pm)| p == &cand_path && *pl == len && *pm == mtime_ns);
            if !is_settled {
                pending = Some((cand_path, len, mtime_ns));
                continue;
            }
            pending = None;

            let Some(next_hash) = compute_binary_hash(&cand_path) else {
                continue;
            };
            if next_hash == rt.running_hash {
                high_water_ns = mtime_ns;
                continue;
            }

            if let Ok(staged_exe) = stage_to_shadow(&cand_path, &rt.shadow_dir) {
                save_watch_breadcrumb(&rt.shadow_dir, &cand_path);
                if let Ok(mut g) = pending_slot.lock() {
                    *g = Some(StagedRebuild {
                        staged_exe,
                        source_exe: cand_path,
                    });
                }
                crate::platform::notify_hud_hotswap(window_token);
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_to_shadow_and_cleanup_handle_platform_suffix() {
        let root = env::temp_dir().join(format!("agy_hud_hotswap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let target_dir = root.join("target").join("release");
        let shadow_dir = root.join("shadow_bin");
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&shadow_dir).unwrap();

        let stale_old = shadow_dir.join(format!("{HUD_BIN_NAME}.1.1.old{}", env::consts::EXE_SUFFIX));
        let stale_tmp = shadow_dir.join(format!(".{HUD_BIN_NAME}.1.1.tmp"));
        fs::write(&stale_old, b"old").unwrap();
        fs::write(&stale_tmp, b"tmp").unwrap();

        let src = target_dir.join(HUD_BIN_NAME);
        fs::write(&src, b"fake-hud-binary-v1").unwrap();
        let staged = stage_to_shadow(&src, &shadow_dir).expect("stage hud");
        assert!(is_in_dir(&staged, &shadow_dir));
        assert!(!stale_old.exists());
        assert!(!stale_tmp.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
