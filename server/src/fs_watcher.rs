//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/fs_watcher.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Zero-crate Win32 `ReadDirectoryChangesW` source watchers (`TODOS.md`, Active `SIDETRACKS.md`, `brain/*/transcript.jsonl`, `conversation_summaries.db`, `projects/*.json`) with debounced SSE + `hud_state.json` emission.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Never watch Active project workspaces recursively (`bWatchSubtree = 0`) so `cargo build` and `git` activity never flood notifications.
//!    - Do:        Keep `FILE_NOTIFY_INFORMATION` buffers 4-byte aligned and bounds-checked.
//!    - Never:     Never add external watcher crates or poll files in a tight loop when blocked in the NT kernel.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::agy_annotations::annotations_dir_path;
use crate::agy_radar_parse::{brain_dir_path, gemini_home_dir, summaries_db_path};
use crate::store::CockpitStore;

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchSignal {
    Todos,
    Projects,
    Transcripts,
    Summaries,
    /// `Some(conv_ids)` for targeted `.pbtxt` changes, `None` for overflow/full rescan.
    Annotations(Option<Vec<String>>),
}

fn norm_dir_key(p: &Path) -> String {
    p.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn file_name_lower(rel_path: &str) -> String {
    rel_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(rel_path)
        .to_ascii_lowercase()
}

pub fn is_relevant_todos_change(rel_name: &str, todos_filename: &str) -> bool {
    let fname = file_name_lower(rel_name);
    if fname.is_empty() || fname.contains(".tmp") {
        return false;
    }
    let target = todos_filename.trim().to_ascii_lowercase();
    fname == "sidetracks.md" || (!target.is_empty() && fname == target)
}

pub fn is_relevant_brain_change(rel_path: &str) -> bool {
    let low = rel_path.replace('\\', "/").to_ascii_lowercase();
    low.ends_with("transcript.jsonl")
}

pub fn is_relevant_antigravity_root_change(rel_name: &str) -> bool {
    let fname = file_name_lower(rel_name);
    matches!(
        fname.as_str(),
        "conversation_summaries.db" | "conversation_summaries.db-wal" | "conversation_summaries.db-shm"
    )
}

pub fn is_relevant_projects_config_change(rel_name: &str) -> bool {
    let fname = file_name_lower(rel_name);
    fname.ends_with(".json") && !fname.contains(".tmp")
}

pub fn is_relevant_annotations_change(rel_name: &str) -> bool {
    let fname = file_name_lower(rel_name);
    fname.ends_with(".pbtxt") && !fname.contains(".tmp")
}

fn annotation_id_from_rel_name(rel_name: &str) -> Option<String> {
    let fname = rel_name.rsplit(['/', '\\']).next().unwrap_or(rel_name).trim();
    let stem = fname.strip_suffix(".pbtxt")?;
    (!stem.is_empty() && !stem.contains(".tmp")).then(|| stem.to_string())
}

#[cfg(any(windows, test))]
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

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::path::Path;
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

    #[repr(C, align(4))]
    struct NotifyBuf([u8; 16384]);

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
        fn CloseHandle(hObject: HANDLE) -> BOOL;
        fn GetLastError() -> DWORD;
    }

    fn to_wide_path(p: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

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
            let handle = unsafe {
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
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }

            loop {
                let mut returned: DWORD = 0;
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        handle,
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
                    let err = unsafe { GetLastError() };
                    if err == ERROR_NOTIFY_ENUM_DIR {
                        if !on_hit(None) {
                            unsafe {
                                let _ = CloseHandle(handle);
                            }
                            return;
                        }
                        continue;
                    }
                    break;
                }
                if returned == 0 {
                    // Buffer overflow fallback signals a dirty state so nothing is silently dropped.
                    if !on_hit(None) {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        return;
                    }
                    continue;
                }
                let matched_names: Vec<String> = parse_notify_filenames(&buf.0, returned as usize)
                    .into_iter()
                    .filter(|n| matches(n))
                    .collect();
                if !matched_names.is_empty() && !on_hit(Some(&matched_names)) {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    return;
                }
            }

            unsafe {
                let _ = CloseHandle(handle);
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

#[cfg(windows)]
fn spawn_dir_watcher<F>(dir: PathBuf, watch_subtree: bool, tx: mpsc::UnboundedSender<WatchSignal>, sig: WatchSignal, matches: F)
where
    F: Fn(&str) -> bool + Send + 'static,
{
    std::thread::spawn(move || {
        win::watch_directory_loop(&dir, watch_subtree, matches, |_| tx.send(sig.clone()).is_ok());
    });
}

#[cfg(windows)]
fn spawn_annotations_watcher(dir: PathBuf, tx: mpsc::UnboundedSender<WatchSignal>) {
    std::thread::spawn(move || {
        win::watch_directory_loop(
            &dir,
            false,
            is_relevant_annotations_change,
            |names| {
                let sig = match names {
                    None => WatchSignal::Annotations(None),
                    Some(list) => {
                        let ids: Vec<String> = list
                            .iter()
                            .filter_map(|n| annotation_id_from_rel_name(n))
                            .collect();
                        if ids.is_empty() {
                            return true;
                        }
                        WatchSignal::Annotations(Some(ids))
                    }
                };
                tx.send(sig).is_ok()
            },
        );
    });
}

#[cfg(not(windows))]
fn spawn_dir_watcher<F>(_dir: PathBuf, _watch_subtree: bool, _tx: mpsc::UnboundedSender<WatchSignal>, _sig: WatchSignal, _matches: F)
where
    F: Fn(&str) -> bool + Send + 'static,
{
}

#[cfg(not(windows))]
fn spawn_annotations_watcher(_dir: PathBuf, _tx: mpsc::UnboundedSender<WatchSignal>) {}

fn register_todo_dirs(
    store: &CockpitStore,
    registered: &mut HashSet<String>,
    todos_fname: &Arc<RwLock<String>>,
    tx: &mpsc::UnboundedSender<WatchSignal>,
) {
    let mut dirs_to_watch: Vec<PathBuf> = Vec::new();
    if let Ok(focus) = store.get_cockpit_focus_state() {
        let tp = focus.todos_path.trim();
        if !tp.is_empty() {
            let p = Path::new(tp);
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && let Ok(mut guard) = todos_fname.write()
            {
                *guard = name.to_string();
            }
            if let Some(parent) = p.parent()
                && parent.is_dir()
            {
                dirs_to_watch.push(parent.to_path_buf());
            }
        }
    }
    if let Ok(fast) = store.build_fast_todos_snapshot(None) {
        for src in store.collect_active_sidetrack_sources(&fast.projects) {
            if let Some(parent) = src.sidetracks_path.parent()
                && parent.is_dir()
            {
                dirs_to_watch.push(parent.to_path_buf());
            }
        }
    }

    for dir in dirs_to_watch {
        let key = norm_dir_key(&dir);
        if registered.insert(key) {
            let fname_ref = todos_fname.clone();
            spawn_dir_watcher(dir, false, tx.clone(), WatchSignal::Todos, move |rel| {
                let target = fname_ref.read().map(|g| g.clone()).unwrap_or_default();
                is_relevant_todos_change(rel, &target)
            });
        }
    }
}

pub fn spawn_source_watchers(store: CockpitStore) {
    let (tx, mut rx) = mpsc::unbounded_channel::<WatchSignal>();
    let todos_fname = Arc::new(RwLock::new("TODOS.md".to_string()));
    let mut registered_todo_dirs = HashSet::new();

    // 1. Recursive Antigravity brain watcher (`transcript.jsonl` only)
    spawn_dir_watcher(
        brain_dir_path(),
        true,
        tx.clone(),
        WatchSignal::Transcripts,
        is_relevant_brain_change,
    );

    // 2. Non-recursive Antigravity app root watcher (`conversation_summaries.db*`)
    if let Some(app_root) = summaries_db_path().parent().map(Path::to_path_buf) {
        spawn_dir_watcher(
            app_root,
            false,
            tx.clone(),
            WatchSignal::Summaries,
            is_relevant_antigravity_root_change,
        );
    }

    // 3. Non-recursive projects config watcher (`~/.gemini/config/projects/*.json`)
    spawn_dir_watcher(
        gemini_home_dir().join("config").join("projects"),
        false,
        tx.clone(),
        WatchSignal::Projects,
        is_relevant_projects_config_change,
    );

    // 4. Non-recursive annotations watcher (`~/.gemini/antigravity/annotations/*.pbtxt`) for instant read/unread sync
    spawn_annotations_watcher(annotations_dir_path(), tx.clone());

    // 5. Initial dynamic non-recursive `TODOS.md` + Active `SIDETRACKS.md` directory watchers
    register_todo_dirs(&store, &mut registered_todo_dirs, &todos_fname, &tx);

    // Re-scan dynamic todo/sidetrack directories when project config or lifecycle changes via API/MCP.
    let mut ev_rx = store.subscribe_events();
    let rescan_tx = tx.clone();
    tokio::spawn(async move {
        while let Ok(ev) = ev_rx.recv().await {
            if ev.kind == "cockpit_updated"
                && (ev.path == "config"
                    || ev.path == "active"
                    || ev.path == "parked"
                    || ev.path == "unused"
                    || ev.path == "auto")
            {
                let _ = rescan_tx.send(WatchSignal::Projects);
            }
        }
    });

    // Debounced coordinator loop
    tokio::spawn(async move {
        let mut todos_deadline: Option<Instant> = None;
        let mut burn_deadline: Option<Instant> = None;
        let mut burn_max_deadline: Option<Instant> = None;
        let mut ann_deadline: Option<Instant> = None;
        let mut ann_max_deadline: Option<Instant> = None;
        let mut ann_full_rescan = false;
        let mut ann_dirty_ids: HashSet<String> = HashSet::new();
        let mut rescan_todos_dirs = false;

        loop {
            let next_deadline = [
                todos_deadline,
                burn_deadline,
                burn_max_deadline,
                ann_deadline,
                ann_max_deadline,
            ]
            .into_iter()
            .flatten()
            .min();

            let maybe_sig = match next_deadline {
                Some(dl) => match tokio::time::timeout_at(dl, rx.recv()).await {
                    Ok(Some(sig)) => Some(sig),
                    Ok(None) => return,
                    Err(_) => None,
                },
                None => match rx.recv().await {
                    Some(sig) => Some(sig),
                    None => return,
                },
            };

            if let Some(sig) = maybe_sig {
                let now = Instant::now();
                match sig {
                    WatchSignal::Todos => {
                        todos_deadline = Some(now + Duration::from_millis(150));
                    }
                    WatchSignal::Projects => {
                        rescan_todos_dirs = true;
                        todos_deadline = Some(now + Duration::from_millis(150));
                    }
                    WatchSignal::Transcripts | WatchSignal::Summaries => {
                        let max_dl = burn_max_deadline
                            .unwrap_or_else(|| now + Duration::from_millis(1200));
                        burn_max_deadline = Some(max_dl);
                        burn_deadline = Some((now + Duration::from_millis(350)).min(max_dl));
                    }
                    WatchSignal::Annotations(maybe_ids) => {
                        match maybe_ids {
                            None => ann_full_rescan = true,
                            Some(ids) => {
                                for id in ids {
                                    ann_dirty_ids.insert(id);
                                }
                            }
                        }
                        let max_dl = ann_max_deadline
                            .unwrap_or_else(|| now + Duration::from_millis(300));
                        ann_max_deadline = Some(max_dl);
                        ann_deadline = Some((now + Duration::from_millis(80)).min(max_dl));
                    }
                }
                continue;
            }

            let now = Instant::now();
            if todos_deadline.is_some_and(|dl| now >= dl) {
                todos_deadline = None;
                let do_rescan = rescan_todos_dirs;
                rescan_todos_dirs = false;
                if do_rescan {
                    register_todo_dirs(&store, &mut registered_todo_dirs, &todos_fname, &tx);
                }
                store.emit("cockpit_updated", "", "fs_todos");
            }

            let ann_due = ann_deadline.is_some_and(|dl| now >= dl)
                || ann_max_deadline.is_some_and(|dl| now >= dl);
            if ann_due {
                ann_deadline = None;
                ann_max_deadline = None;
                let do_full = ann_full_rescan;
                ann_full_rescan = false;
                let dirty_batch: Vec<String> = ann_dirty_ids.drain().collect();
                let st = store.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let changed = if do_full {
                        st.refresh_unread_state(None)
                    } else {
                        st.refresh_unread_state(Some(&dirty_batch))
                    };
                    if changed {
                        st.emit("cockpit_updated", "", "annotations");
                    }
                })
                .await;
            }

            let burn_due = burn_deadline.is_some_and(|dl| now >= dl)
                || burn_max_deadline.is_some_and(|dl| now >= dl);
            if burn_due {
                burn_deadline = None;
                burn_max_deadline = None;
                let st = store.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let (_, changed) = st.refresh_token_burn_tick();
                    if !changed {
                        let _ = st.write_hud_state_if_changed();
                    }
                    if st.has_sse_subscribers() {
                        let _ = st.check_ls_digest_and_emit();
                    }
                })
                .await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_relevant_files_and_ignores_temp_or_unrelated_writes() {
        assert!(is_relevant_todos_change("TODOS.md", "TODOS.md"));
        assert!(is_relevant_todos_change("sidetracks.md", "TODOS.md"));
        assert!(!is_relevant_todos_change("TODOS.md.tmp.1234", "TODOS.md"));
        assert!(!is_relevant_todos_change("server/src/main.rs", "TODOS.md"));

        assert!(is_relevant_brain_change(
            "abc-123\\.system_generated\\logs\\transcript.jsonl"
        ));
        assert!(!is_relevant_brain_change("abc-123\\scratch\\notes.md"));

        assert!(is_relevant_antigravity_root_change("conversation_summaries.db"));
        assert!(is_relevant_antigravity_root_change("conversation_summaries.db-wal"));
        assert!(!is_relevant_antigravity_root_change("other.sqlite"));

        assert!(is_relevant_projects_config_change("38102aa8.json"));
        assert!(!is_relevant_projects_config_change("38102aa8.json.tmp"));
        assert!(!is_relevant_projects_config_change("README.md"));

        assert!(is_relevant_annotations_change("5cca881b-410b-4b5d-9f0c-4852a5c265e9.pbtxt"));
        assert!(!is_relevant_annotations_change("5cca881b.pbtxt.tmp"));
        assert!(!is_relevant_annotations_change("notes.md"));
        assert_eq!(
            annotation_id_from_rel_name("dir\\5cca881b-410b-4b5d-9f0c-4852a5c265e9.pbtxt"),
            Some("5cca881b-410b-4b5d-9f0c-4852a5c265e9".to_string())
        );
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
        buf[e1_padded + 8..e1_padded + 12].copy_from_slice(&((name2.len() * 2) as u32).to_le_bytes());
        for (i, u) in name2.iter().enumerate() {
            buf[e1_padded + 12 + i * 2..e1_padded + 14 + i * 2].copy_from_slice(&u.to_le_bytes());
        }

        let names = parse_notify_filenames(&buf, buf.len());
        assert_eq!(names, vec!["SIDETRACKS.md", "TODOS.md"]);
    }
}
