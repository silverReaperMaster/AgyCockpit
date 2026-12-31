//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/fs_watcher.rs
//!
//! 1. RESPONSIBILITY:
//!    - Portable source-file watcher coordinator (`TODOS.md`, `brain/*/transcript.jsonl`, `conversation_summaries.db`, `projects/*.json`, `annotations/*.pbtxt`) driving debounced SSE and `hud_state.json` refreshes.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: Relevance predicates (`is_relevant_*`), watcher thread registration, and the multi-deadline Tokio debounce loop.
//!    - Excludes: OS-specific `ReadDirectoryChangesW` / polling syscalls (delegated to `crate::platform::watch_directory_loop`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Never watch project source workspaces recursively (`watch_subtree = false` on `TODOS.md` parent dirs) so `cargo build` and `git` activity never flood notifications.
//!    - Zero `unsafe` blocks or raw OS `#[cfg]` branches inside `fs_watcher.rs`.
//! 4. DATA & MUTABILITY:
//!    - Shares dynamic `TODOS.md` target filename via `Arc<RwLock<String>>` and coordinates signals over an unbounded Tokio `mpsc` channel.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and relevance-filter unit tests.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::agy_annotations::annotations_dir_path;
use crate::agy_radar_parse::{brain_dir_path, gemini_home_dir, summaries_db_path};
use crate::platform::watch_directory_loop;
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
    !target.is_empty() && fname == target
}

pub fn is_relevant_brain_change(rel_path: &str) -> bool {
    let low = rel_path.replace('\\', "/").to_ascii_lowercase();
    low.ends_with("transcript.jsonl")
}

pub fn is_relevant_antigravity_root_change(rel_name: &str) -> bool {
    let fname = file_name_lower(rel_name);
    matches!(
        fname.as_str(),
        "conversation_summaries.db"
            | "conversation_summaries.db-wal"
            | "conversation_summaries.db-shm"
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

fn spawn_dir_watcher<F>(
    dir: PathBuf,
    watch_subtree: bool,
    tx: mpsc::UnboundedSender<WatchSignal>,
    sig: WatchSignal,
    matches: F,
) where
    F: Fn(&str) -> bool + Send + 'static,
{
    std::thread::spawn(move || {
        watch_directory_loop(&dir, watch_subtree, matches, |_| tx.send(sig.clone()).is_ok());
    });
}

fn spawn_annotations_watcher(dir: PathBuf, tx: mpsc::UnboundedSender<WatchSignal>) {
    std::thread::spawn(move || {
        watch_directory_loop(&dir, false, is_relevant_annotations_change, |names| {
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
        });
    });
}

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

    // 4. Non-recursive annotations watcher (`~/.gemini/antigravity/annotations/*.pbtxt`)
    spawn_annotations_watcher(annotations_dir_path(), tx.clone());

    // 5. Initial dynamic non-recursive `TODOS.md` directory watcher
    register_todo_dirs(&store, &mut registered_todo_dirs, &todos_fname, &tx);

    // Re-scan dynamic `TODOS.md` directory when config changes via API/MCP.
    let mut ev_rx = store.subscribe_events();
    let rescan_tx = tx.clone();
    tokio::spawn(async move {
        while let Ok(ev) = ev_rx.recv().await {
            if ev.kind == "cockpit_updated" && ev.path == "config" {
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
                        let max_dl =
                            ann_max_deadline.unwrap_or_else(|| now + Duration::from_millis(300));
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
        assert!(!is_relevant_todos_change("sidetracks.md", "TODOS.md"));
        assert!(!is_relevant_todos_change("TODOS.md.tmp.1234", "TODOS.md"));
        assert!(!is_relevant_todos_change("server/src/main.rs", "TODOS.md"));

        assert!(is_relevant_brain_change(
            "abc-123\\.system_generated\\logs\\transcript.jsonl"
        ));
        assert!(!is_relevant_brain_change("abc-123\\scratch\\notes.md"));

        assert!(is_relevant_antigravity_root_change("conversation_summaries.db"));
        assert!(is_relevant_antigravity_root_change(
            "conversation_summaries.db-wal"
        ));
        assert!(!is_relevant_antigravity_root_change("other.sqlite"));

        assert!(is_relevant_projects_config_change("38102aa8.json"));
        assert!(!is_relevant_projects_config_change("38102aa8.json.tmp"));
        assert!(!is_relevant_projects_config_change("README.md"));

        assert!(is_relevant_annotations_change(
            "5cca881b-410b-4b5d-9f0c-4852a5c265e9.pbtxt"
        ));
        assert!(!is_relevant_annotations_change("5cca881b.pbtxt.tmp"));
        assert!(!is_relevant_annotations_change("notes.md"));
        assert_eq!(
            annotation_id_from_rel_name("dir\\5cca881b-410b-4b5d-9f0c-4852a5c265e9.pbtxt"),
            Some("5cca881b-410b-4b5d-9f0c-4852a5c265e9".to_string())
        );
    }
}
