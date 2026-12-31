//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/hotswap.rs
//!
//! 1. RESPONSIBILITY:
//!    - Shadow-binary staging (`~/.agy-cockpit/bin/`) and lock-free `target/` rebuild watcher enabling `LNK1104`-free `cargo build` runs and `< 200 ms` hot-restart handoffs.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `BootstrapMode`, `ShadowWatchRuntime`, `StagedRebuild`, `prepare_process`, `stage_to_shadow`, `stage_hud_if_available`, `spawn_shadow_process`, and `spawn_rebuild_watcher`.
//!    - Excludes: Tokio Axum listener handoff bind retry (`main.rs`) and HUD process watchdog (`agy_cockpit.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Require `2` settled `(len, mtime_ns)` ticks plus a changed 64-bit FNV-1a binary hash before hot-restarting, and defer hotswap up to `95 s` while live `ask_architect` waiters are active.
//!    - Never shadow-fork `--mcp` stdio sessions or launch `agy-hud` directly out of `target/`.
//! 4. DATA & MUTABILITY:
//!    - Atomically stages binaries into `~/.agy-cockpit/bin/` via PID/timestamp temp files and retires locked `.exe` files to `.old.exe`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `stage_to_shadow_copies_and_deduplicates_identical_binaries` unit tests.

use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;

use crate::store::CockpitStore;

pub const SERVER_BIN_NAME: &str = if cfg!(windows) {
    "agy-cockpit-server.exe"
} else {
    "agy-cockpit-server"
};

pub const HUD_BIN_NAME: &str = if cfg!(windows) {
    "agy-hud.exe"
} else {
    "agy-hud"
};

#[derive(Debug)]
pub enum BootstrapMode {
    /// Delegated execution to `~/.agy-cockpit/bin/` (or server already up); caller should exit `0`.
    ExitImmediately,
    /// Continue running in the current process (`--mcp`, `--no-shadow`, or active shadow daemon).
    RunHere(Option<ShadowWatchRuntime>),
}

#[derive(Debug, Clone)]
pub struct ShadowWatchRuntime {
    pub handoff: bool,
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

pub fn file_len_and_mtime_ns(path: &Path) -> Option<(u64, u128)> {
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

/// Streams a file in 64 KB stack chunks to compute a 64-bit FNV-1a content fingerprint.
pub fn compute_binary_hash(path: &Path) -> Option<u64> {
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

pub fn cleanup_stale_shadow_files(shadow_dir: &Path, bin_name: &str) {
    let current_key = env::current_exe().ok().map(|p| norm_path_key(&p));
    let exe_suffix = env::consts::EXE_SUFFIX;
    let stem_prefix = format!("{}-", bin_name.trim_end_matches(".exe")).to_ascii_lowercase();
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
        let is_fallback_bin = name.starts_with(&stem_prefix)
            && if exe_suffix.is_empty() {
                name[stem_prefix.len()..]
                    .chars()
                    .all(|c| c.is_ascii_digit())
                    && name.len() > stem_prefix.len()
            } else {
                name.ends_with(exe_suffix)
            };
        if name.ends_with(".old.exe")
            || name.ends_with(".old")
            || name.ends_with(".tmp")
            || is_fallback_bin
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

/// Atomically stages `src` into `shadow_dir/bin_name`, renaming any currently executing destination `.exe` to `.old.exe` on Windows NTFS.
pub fn stage_to_shadow(src: &Path, shadow_dir: &Path, bin_name: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(shadow_dir).map_err(|e| format!("create shadow dir: {e}"))?;
    cleanup_stale_shadow_files(shadow_dir, bin_name);

    let dest = shadow_dir.join(bin_name);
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
    let tmp = shadow_dir.join(format!(".{bin_name}.{pid}.{ts}.tmp"));
    fs::copy(src, &tmp).map_err(|e| format!("copy to shadow tmp: {e}"))?;

    let exe_suffix = env::consts::EXE_SUFFIX;
    if dest.exists() && fs::remove_file(&dest).is_err() {
        let retired = shadow_dir.join(format!("{bin_name}.{pid}.{ts}.old{exe_suffix}"));
        let _ = fs::rename(&dest, &retired);
    }

    if fs::rename(&tmp, &dest).is_ok() {
        return Ok(dest);
    }

    let stem = bin_name.trim_end_matches(".exe");
    let fallback = shadow_dir.join(format!("{stem}-{ts}{exe_suffix}"));
    if let Err(e) = fs::rename(&tmp, &fallback) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename shadow fallback: {e}"));
    }
    Ok(fallback)
}

fn watch_breadcrumb_path(shadow_dir: &Path, bin_name: &str) -> PathBuf {
    shadow_dir.join(format!("{bin_name}.watch"))
}

fn save_watch_breadcrumb(shadow_dir: &Path, bin_name: &str, target_exe: &Path) {
    let _ = fs::write(
        watch_breadcrumb_path(shadow_dir, bin_name),
        target_exe.to_string_lossy().as_bytes(),
    );
}

fn read_watch_breadcrumb(shadow_dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let raw = fs::read_to_string(watch_breadcrumb_path(shadow_dir, bin_name)).ok()?;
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

pub fn collect_watch_candidates(
    explicit_watch: Option<&Path>,
    shadow_dir: &Path,
    bin_name: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(exp) = explicit_watch {
        push_candidate(&mut out, shadow_dir, exp.to_path_buf());
    }
    if let Some(saved) = read_watch_breadcrumb(shadow_dir, bin_name) {
        push_candidate(&mut out, shadow_dir, saved);
    }
    if let Some(rt_target) = env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        push_candidate(&mut out, shadow_dir, rt_target.join("release").join(bin_name));
        push_candidate(&mut out, shadow_dir, rt_target.join("debug").join(bin_name));
    }
    if let Some(ct_target) = option_env!("CARGO_TARGET_DIR").map(PathBuf::from) {
        push_candidate(&mut out, shadow_dir, ct_target.join("release").join(bin_name));
        push_candidate(&mut out, shadow_dir, ct_target.join("debug").join(bin_name));
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent() {
        push_candidate(&mut out, shadow_dir, repo_root.join("target").join("release").join(bin_name));
        push_candidate(&mut out, shadow_dir, repo_root.join("target").join("debug").join(bin_name));
    }
    push_candidate(&mut out, shadow_dir, manifest_dir.join("target").join("release").join(bin_name));
    push_candidate(&mut out, shadow_dir, manifest_dir.join("target").join("debug").join(bin_name));
    out
}

/// Stages the freshest `agy-hud.exe` into `~/.agy-cockpit/bin/agy-hud.exe` (or returns existing shadow binary) so `target/` stays unlocked.
pub fn stage_hud_if_available(shadow_dir: &Path) -> Option<PathBuf> {
    let candidates = collect_watch_candidates(None, shadow_dir, HUD_BIN_NAME);
    if let Some((newest_src, _)) = newest_existing_candidate(&candidates)
        && let Ok(staged) = stage_to_shadow(&newest_src, shadow_dir, HUD_BIN_NAME)
    {
        save_watch_breadcrumb(shadow_dir, HUD_BIN_NAME, &newest_src);
        return Some(staged);
    }
    let existing = shadow_dir.join(HUD_BIN_NAME);
    if existing.is_file() {
        return Some(existing);
    }
    if let Ok(exe) = env::current_exe()
        && let Some(sibling) = exe.parent().map(|d| d.join(HUD_BIN_NAME))
        && sibling.is_file()
    {
        return stage_to_shadow(&sibling, shadow_dir, HUD_BIN_NAME).ok().or(Some(sibling));
    }
    None
}

fn strip_internal_args(raw_args: &[String]) -> Vec<String> {
    let mut cleaned = Vec::new();
    let mut it = raw_args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--hotswap-handoff" => {}
            "--watch-bin" => {
                let _ = it.next();
            }
            _ => cleaned.push(arg.clone()),
        }
    }
    cleaned
}

pub fn spawn_shadow_process(
    staged_exe: &Path,
    watch_source: Option<&Path>,
    handoff: bool,
) -> Result<(), String> {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let mut forward_args = strip_internal_args(&raw_args);
    if handoff {
        forward_args.push("--hotswap-handoff".to_string());
    }
    if let Some(src) = watch_source {
        forward_args.push("--watch-bin".to_string());
        forward_args.push(src.to_string_lossy().into_owned());
    }

    let mut cmd = Command::new(staged_exe);
    if let Ok(cwd) = env::current_dir() {
        cmd.current_dir(cwd);
    }
    cmd.args(&forward_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    crate::platform::configure_no_window_command(&mut cmd);

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("spawn shadow binary {}: {e}", staged_exe.display()))
}

pub fn is_port_reachable(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(60)).is_ok()
}

/// Ensures `agy-cockpit-server` executes out of `~/.agy-cockpit/bin/` so `target/` never hits `LNK1104` locks during `cargo build`.
pub fn prepare_process(
    port: u16,
    mcp_stdio: bool,
    no_shadow: bool,
    explicit_watch: Option<&Path>,
    handoff: bool,
) -> BootstrapMode {
    if mcp_stdio || no_shadow {
        return BootstrapMode::RunHere(None);
    }
    let Ok(current_exe) = env::current_exe() else {
        return BootstrapMode::RunHere(None);
    };
    let shadow_dir = agy_cockpit_bin_dir();

    if !is_in_dir(&current_exe, &shadow_dir) {
        save_watch_breadcrumb(&shadow_dir, SERVER_BIN_NAME, &current_exe);
        let shadow_target = shadow_dir.join(SERVER_BIN_NAME);
        if is_port_reachable(port)
            && let (Some(ch), Some(sh)) = (
                compute_binary_hash(&current_exe),
                compute_binary_hash(&shadow_target),
            )
            && ch == sh
        {
            println!("AgyCockpit Server already active on http://127.0.0.1:{port}");
            return BootstrapMode::ExitImmediately;
        }
        if let Ok(staged) = stage_to_shadow(&current_exe, &shadow_dir, SERVER_BIN_NAME)
            && spawn_shadow_process(&staged, Some(&current_exe), handoff).is_ok()
        {
            println!(
                "AgyCockpit Server running from shadow hot-swap binary ({})",
                staged.display()
            );
            return BootstrapMode::ExitImmediately;
        }
        return BootstrapMode::RunHere(None);
    }

    cleanup_stale_shadow_files(&shadow_dir, SERVER_BIN_NAME);
    let watch_candidates = collect_watch_candidates(explicit_watch, &shadow_dir, SERVER_BIN_NAME);
    let running_hash = compute_binary_hash(&current_exe).unwrap_or(0);
    let self_mtime_ns = file_len_and_mtime_ns(&current_exe).map(|(_, m)| m).unwrap_or(0);

    // If launched cold from `~/.agy-cockpit/bin/` while a fresher build sits in `target/`, upgrade immediately.
    if !handoff
        && let Some((newest_src, newest_mtime)) = newest_existing_candidate(&watch_candidates)
        && newest_mtime > self_mtime_ns
        && let Some(nh) = compute_binary_hash(&newest_src)
        && nh != running_hash
        && let Ok(staged) = stage_to_shadow(&newest_src, &shadow_dir, SERVER_BIN_NAME)
        && spawn_shadow_process(&staged, Some(&newest_src), true).is_ok()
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
        handoff,
        shadow_dir,
        running_hash,
        boot_ceiling_ns,
        watch_candidates,
    }))
}

fn newest_existing_candidate(candidates: &[PathBuf]) -> Option<(PathBuf, u128)> {
    candidates
        .iter()
        .filter_map(|p| file_len_and_mtime_ns(p).map(|(_, m)| (p.clone(), m)))
        .max_by_key(|(_, m)| *m)
}

/// Polls watched `target/` binaries on a dedicated OS thread (`900 ms`), deferring swap while live `ask_architect` waiters are in-flight.
pub fn spawn_rebuild_watcher(
    rt: ShadowWatchRuntime,
    store: CockpitStore,
) -> oneshot::Receiver<StagedRebuild> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let mut pending: Option<(PathBuf, u64, u128)> = None;
        let mut high_water_ns = rt.boot_ceiling_ns;

        loop {
            std::thread::sleep(Duration::from_millis(900));
            if tx.is_closed() {
                return;
            }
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

            // Defer restart while an agent is actively awaiting a live `ask_architect` oneshot (max 95s grace).
            let mut waited_secs = 0u32;
            while store.has_live_ask_waiters() && waited_secs < 95 {
                if tx.is_closed() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
                waited_secs += 1;
            }

            if let Ok(staged_exe) = stage_to_shadow(&cand_path, &rt.shadow_dir, SERVER_BIN_NAME) {
                save_watch_breadcrumb(&rt.shadow_dir, SERVER_BIN_NAME, &cand_path);
                let _ = tx.send(StagedRebuild {
                    staged_exe,
                    source_exe: cand_path,
                });
                return;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_to_shadow_copies_and_deduplicates_identical_binaries() {
        let root = env::temp_dir().join(format!("agy_hotswap_srv_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let target_dir = root.join("target").join("release");
        let shadow_dir = root.join("shadow_bin");
        fs::create_dir_all(&target_dir).unwrap();

        let src = target_dir.join(SERVER_BIN_NAME);
        fs::write(&src, b"fake-agy-binary-v1").unwrap();
        let h1 = compute_binary_hash(&src).expect("hash v1");

        let staged1 = stage_to_shadow(&src, &shadow_dir, SERVER_BIN_NAME).expect("stage v1");
        assert!(is_in_dir(&staged1, &shadow_dir));
        assert_eq!(compute_binary_hash(&staged1), Some(h1));

        let staged_same = stage_to_shadow(&src, &shadow_dir, SERVER_BIN_NAME).expect("stage same");
        assert_eq!(staged1, staged_same);

        fs::write(&src, b"fake-agy-binary-v2-updated").unwrap();
        let h2 = compute_binary_hash(&src).expect("hash v2");
        assert_ne!(h1, h2);
        let staged2 = stage_to_shadow(&src, &shadow_dir, SERVER_BIN_NAME).expect("stage v2");
        assert_eq!(compute_binary_hash(&staged2), Some(h2));

        let _ = fs::remove_dir_all(&root);
    }
}
