//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/store_hud.rs
//!
//! 1. RESPONSIBILITY:
//!    - Correlates incremental `.pbtxt` read/unread/waiting state with `conversation_summaries.db` and writes coalesced, deduplicated `hud_state.json` snapshots for `agy-hud`.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `HudSlimSnapshot`, `CachedUnreadState`, `refresh_unread_state`, `cached_unread_for`, `resolve_live_unread`, `build_hud_slim_snapshot`, and `write_hud_state_if_changed`.
//!    - Excludes: Core SQLite connection management, RAM-only LS pairing, and SSE channel broadcast (`store.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Derive `hud_state_path()` strictly from `self.db_path.parent()` so temp-dir unit tests never touch `~/.agy-cockpit/hud_state.json`.
//!    - Never emit `ANTIGRAVITY_CSRF_TOKEN` or `auth.token` inside `HudSlimSnapshot` or `hud_state.json`.
//! 4. DATA & MUTABILITY:
//!    - Guards `CachedUnreadState` and `last_hud_json` behind `Mutex`, coalescing rapid state bursts via a `25 ms` bounded `mpsc::sync_channel(1)` writer thread.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and atomic deduplication + unread DTO contract unit tests.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agy_annotations::{
    ResolvedUnreadState, UnreadChatRow, annotations_dir_path, compute_is_unread,
};
use crate::agy_cockpit::{AskArchitectCard, CockpitFocusState};
use crate::agy_radar_parse::summaries_db_path;
use crate::agy_todos::CockpitTodosSnapshot;
use crate::agy_token_burn::{ActiveFrontierChat, HudTokenBurnDto, load_summary_meta_map};
use crate::antigravity_bridge::resolve_default_project_spine;
use crate::platform::set_owner_only_file;
use crate::store::CockpitStore;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudSlimSnapshot {
    #[serde(default)]
    pub server_port: u16,
    pub focus: CockpitFocusState,
    pub asks: Vec<AskArchitectCard>,
    pub todos: CockpitTodosSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_burn: Option<HudTokenBurnDto>,
    #[serde(default)]
    pub active_chats: Vec<ActiveFrontierChat>,
    #[serde(default)]
    pub unread_count: usize,
    #[serde(default)]
    pub unread_chats: Vec<UnreadChatRow>,
    #[serde(default)]
    pub waiting_count: usize,
    #[serde(default)]
    pub waiting_chats: Vec<UnreadChatRow>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CachedUnreadState {
    pub by_id: HashMap<String, ResolvedUnreadState>,
    pub unread_chats: Vec<UnreadChatRow>,
    pub waiting_chats: Vec<UnreadChatRow>,
}

impl CockpitStore {
    /// Incrementally updates `.pbtxt` read/unread state correlated against read-only `conversation_summaries.db`.
    /// Pass `Some(ids)` on targeted watcher hits so only modified `.pbtxt` file(s) are stat'd.
    pub(crate) fn refresh_unread_state(&self, dirty_ids: Option<&[String]>) -> bool {
        let ann_dir = annotations_dir_path();
        match dirty_ids {
            Some(ids) => self.annotations.refresh_dirty(&ann_dir, ids),
            None => self.annotations.refresh_all_dir(&ann_dir),
        }
        let summaries = load_summary_meta_map(&summaries_db_path());
        let ann_map = self.annotations.snapshot_map();

        let mut by_id: HashMap<String, ResolvedUnreadState> =
            HashMap::with_capacity(summaries.len());
        let mut unread_chats: Vec<UnreadChatRow> = Vec::new();
        let mut waiting_chats: Vec<UnreadChatRow> = Vec::new();

        for (cid, meta) in &summaries {
            let ann = ann_map.get(cid).copied().unwrap_or_default();
            let archived = meta.archived || ann.archived;
            let is_cli = meta.source == "CORTEX_TRAJECTORY_SOURCE_CLI"
                || meta.project_id == "default-cli-project";
            let effective_view_ns = ann.last_user_view_time_ns.or_else(|| {
                (ann.file_exists && !is_cli && meta.step_count > 0).then_some(0)
            });
            let is_unread = if meta.is_child
                || archived
                || is_cli
                || (meta.is_running && !ann.marked_as_unread)
            {
                false
            } else {
                compute_is_unread(
                    ann.marked_as_unread,
                    &meta.raw_status,
                    meta.last_modified_ns,
                    effective_view_ns,
                )
            };
            let explicit_wait = !meta.is_child
                && !archived
                && !is_cli
                && !meta.is_running
                && (ann.is_wait_tagged || meta.title.contains("[WAIT]"));
            let passive_or_done = ann.is_passive_or_done
                || ["[DONE]", "[HOLD]", "[TODO]", "[INFO]"]
                    .iter()
                    .any(|b| meta.title.contains(b));
            let auto_wait = !explicit_wait
                && is_unread
                && !passive_or_done
                && !meta.is_running
                && crate::agy_radar_parse::read_transcript_tail_signal(cid)
                    .is_some_and(|t| t.last_speaker == "MODEL" && t.has_question);
            let is_waiting = explicit_wait || auto_wait;
            by_id.insert(
                cid.clone(),
                ResolvedUnreadState {
                    is_unread,
                    marked_as_unread: ann.marked_as_unread,
                    is_waiting,
                    last_user_view_time_ms: ann.last_user_view_time_ms,
                    last_modified_time_ms: meta.last_modified_ms,
                    archived,
                },
            );
            let label = if !meta.title.trim().is_empty() {
                meta.title.trim().to_string()
            } else {
                cid.chars().take(12).collect()
            };
            if is_unread {
                unread_chats.push(UnreadChatRow {
                    conversation_id: cid.clone(),
                    project_id: meta.project_id.clone(),
                    project_name: String::new(),
                    spine_hex: String::new(),
                    label: label.clone(),
                    is_unread: true,
                    marked_as_unread: ann.marked_as_unread,
                    is_waiting,
                    last_user_view_time_ms: ann.last_user_view_time_ms,
                    last_modified_time_ms: meta.last_modified_ms,
                    is_running: meta.is_running,
                });
            }
            if is_waiting {
                waiting_chats.push(UnreadChatRow {
                    conversation_id: cid.clone(),
                    project_id: meta.project_id.clone(),
                    project_name: String::new(),
                    spine_hex: String::new(),
                    label,
                    is_unread,
                    marked_as_unread: ann.marked_as_unread,
                    is_waiting: true,
                    last_user_view_time_ms: ann.last_user_view_time_ms,
                    last_modified_time_ms: meta.last_modified_ms,
                    is_running: false,
                });
            }
        }

        unread_chats.sort_by(|a, b| {
            b.marked_as_unread
                .cmp(&a.marked_as_unread)
                .then_with(|| b.last_modified_time_ms.cmp(&a.last_modified_time_ms))
                .then_with(|| a.conversation_id.cmp(&b.conversation_id))
        });
        waiting_chats.sort_by(|a, b| {
            b.last_modified_time_ms
                .cmp(&a.last_modified_time_ms)
                .then_with(|| a.conversation_id.cmp(&b.conversation_id))
        });

        let Ok(mut guard) = self.unread_state.lock() else {
            return false;
        };
        let changed = guard.unread_chats != unread_chats
            || guard.waiting_chats != waiting_chats
            || guard.by_id != by_id;
        guard.by_id = by_id;
        guard.unread_chats = unread_chats;
        guard.waiting_chats = waiting_chats;
        changed
    }

    /// Returns cached read/unread state for `conv_id` without touching disk (sub-microsecond).
    pub(crate) fn cached_unread_for(&self, conv_id: &str) -> ResolvedUnreadState {
        self.unread_state
            .lock()
            .ok()
            .and_then(|g| g.by_id.get(conv_id).copied())
            .unwrap_or_default()
    }

    /// Evaluates live read/unread state directly against `(len, mtime_ns)`-cached `.pbtxt` + summary metadata.
    pub(crate) fn resolve_live_unread(
        &self,
        conv_id: &str,
        summary_status: Option<&str>,
        summary_lmt_ns: Option<i64>,
        fallback_ls_status: &str,
        fallback_ls_update_ns: Option<i64>,
    ) -> ResolvedUnreadState {
        let ann = self.annotations.get_for_id(&annotations_dir_path(), conv_id);
        let raw_status = summary_status
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_ls_status);
        let effective_lmt_ns = match (summary_lmt_ns, fallback_ls_update_ns) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let effective_view_ns = ann
            .last_user_view_time_ns
            .or_else(|| ann.file_exists.then_some(0));
        let is_unread = compute_is_unread(
            ann.marked_as_unread,
            raw_status,
            effective_lmt_ns,
            effective_view_ns,
        );
        ResolvedUnreadState {
            is_unread,
            marked_as_unread: ann.marked_as_unread,
            is_waiting: false,
            last_user_view_time_ms: ann.last_user_view_time_ms,
            last_modified_time_ms: effective_lmt_ns.map(|ns| ns / 1_000_000),
            archived: ann.archived,
        }
    }

    /// Derives `hud_state.json` strictly from `self.db_path.parent()` so unit tests stay isolated.
    pub fn hud_state_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("hud_state.json")
    }

    fn infer_spine_hex_from_label(label: &str) -> &'static str {
        match label.trim_start().chars().next() {
            Some('🔵') => "#38bdf8",
            Some('🟠') => "#f97316",
            Some('🔴') => "#ef4444",
            Some('🟢') => "#22c55e",
            Some('🟣') => "#a855f7",
            Some('🟡') => "#eab308",
            Some('🟤') => "#d97706",
            _ => "#38bdf8",
        }
    }

    /// Loads non-expired chat rename records (`recent-renames.json`, 10-minute TTL).
    fn load_recent_renames(&self, now_ms: u64) -> HashMap<String, String> {
        const TTL_MS: u64 = 600_000;
        let mut out = HashMap::new();
        let path = self.recent_renames_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return out;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return out;
        };
        let Some(map) = val.as_object() else {
            return out;
        };
        for (conv_id, entry) in map {
            let renamed_at = entry
                .get("renamed_at_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if renamed_at > 0 && now_ms.saturating_sub(renamed_at) <= TTL_MS {
                let prev = entry
                    .get("prev_title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let next = entry
                    .get("new_title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !next.is_empty() && !crate::agy_radar_parse::topic_changed(prev, next) {
                    continue;
                }
                out.insert(conv_id.clone(), prev.to_string());
            }
        }
        out
    }

    pub fn build_hud_slim_snapshot(&self) -> Result<HudSlimSnapshot, String> {
        let fast = self.build_fast_todos_snapshot(None)?;
        let latest_burn = self.token_burn.latest();
        let token_burn = latest_burn.as_ref().map(HudTokenBurnDto::from);

        let proj_map: HashMap<&str, (&str, &str)> = fast
            .projects
            .iter()
            .map(|p| {
                (
                    p.agy_project_id.as_str(),
                    (p.name.as_str(), p.spine_hex.as_str()),
                )
            })
            .collect();

        let recent_renames = self.load_recent_renames(crate::agy_cockpit::now_ms());

        let (unread_by_id, mut unread_chats, mut waiting_chats) = self
            .unread_state
            .lock()
            .map(|g| {
                (
                    g.by_id.clone(),
                    g.unread_chats.clone(),
                    g.waiting_chats.clone(),
                )
            })
            .unwrap_or_default();

        let mut active_chats: Vec<ActiveFrontierChat> =
            latest_burn.map(|b| b.active_chats).unwrap_or_default();

        let decorate_proj =
            |pid: &str, label: &str, project_name: &mut String, spine_hex: &mut String| {
                let (def_name, _, def_hex) = resolve_default_project_spine(pid);
                if let Some(&(pname, phex)) = proj_map.get(pid) {
                    if project_name.is_empty() && !pname.is_empty() {
                        *project_name = pname.to_string();
                    }
                    if spine_hex.is_empty() && !phex.is_empty() {
                        *spine_hex = phex.to_string();
                    }
                } else if project_name.is_empty() && !def_name.is_empty() {
                    *project_name = def_name.to_string();
                }
                if spine_hex.is_empty() {
                    let hex = if !pid.trim().is_empty() {
                        def_hex
                    } else {
                        Self::infer_spine_hex_from_label(label)
                    };
                    *spine_hex = hex.to_string();
                }
            };

        for row in &mut active_chats {
            if let Some(prev) = recent_renames.get(&row.conversation_id) {
                row.recently_renamed = true;
                row.prev_label = prev.clone();
            }
            if let Some(u) = unread_by_id.get(&row.conversation_id) {
                row.is_unread = u.is_unread;
                row.marked_as_unread = u.marked_as_unread;
                row.is_waiting = u.is_waiting && !row.is_running;
                row.last_user_view_time_ms = u.last_user_view_time_ms;
            }
            if !row.is_running && !row.is_waiting && row.label.contains("[WAIT]") {
                row.is_waiting = true;
            }
            if !row.is_running
                && !row.is_waiting
                && row.is_unread
                && row.last_turn_age_secs <= 900
                && !["[DONE]", "[HOLD]", "[TODO]", "[INFO]"]
                    .iter()
                    .any(|b| row.label.contains(b))
                && crate::agy_radar_parse::read_transcript_tail_signal(&row.conversation_id)
                    .is_some_and(|t| t.last_speaker == "MODEL" && t.has_question)
            {
                row.is_waiting = true;
                if !waiting_chats
                    .iter()
                    .any(|w| w.conversation_id == row.conversation_id)
                {
                    waiting_chats.push(UnreadChatRow {
                        conversation_id: row.conversation_id.clone(),
                        project_id: row.project_id.clone(),
                        project_name: row.project_name.clone(),
                        spine_hex: row.spine_hex.clone(),
                        label: row.label.clone(),
                        is_unread: true,
                        marked_as_unread: row.marked_as_unread,
                        is_waiting: true,
                        last_user_view_time_ms: row.last_user_view_time_ms,
                        last_modified_time_ms: None,
                        is_running: false,
                    });
                }
            }
            decorate_proj(
                &row.project_id,
                &row.label,
                &mut row.project_name,
                &mut row.spine_hex,
            );
        }

        for row in &mut unread_chats {
            decorate_proj(
                &row.project_id,
                &row.label,
                &mut row.project_name,
                &mut row.spine_hex,
            );
        }

        for row in &mut waiting_chats {
            decorate_proj(
                &row.project_id,
                &row.label,
                &mut row.project_name,
                &mut row.spine_hex,
            );
        }

        active_chats.sort_by(|a, b| {
            b.is_waiting
                .cmp(&a.is_waiting)
                .then_with(|| b.is_running.cmp(&a.is_running))
                .then_with(|| a.last_turn_age_secs.cmp(&b.last_turn_age_secs))
        });

        let unread_count = unread_chats.len();
        let waiting_count = waiting_chats.len();

        Ok(HudSlimSnapshot {
            server_port: self.port,
            focus: fast.focus,
            asks: fast.asks,
            todos: fast.todos,
            token_burn,
            active_chats,
            unread_count,
            unread_chats,
            waiting_count,
            waiting_chats,
        })
    }

    pub fn write_hud_state_if_changed(&self) -> Result<bool, String> {
        let snap = self.build_hud_slim_snapshot()?;
        let json = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
        if self
            .last_hud_json
            .lock()
            .ok()
            .is_some_and(|prev| *prev == json)
            && self.hud_state_path().is_file()
        {
            return Ok(false);
        }

        let dest = self.hud_state_path();
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = dest.with_extension(format!("json.tmp.{}", std::process::id()));

        let mut last_err = String::new();
        let mut wrote = false;
        for attempt in 0..4 {
            match fs::write(&tmp, json.as_bytes()).and_then(|()| fs::rename(&tmp, &dest)) {
                Ok(()) => {
                    wrote = true;
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    if fs::write(&dest, json.as_bytes()).is_ok() {
                        let _ = fs::remove_file(&tmp);
                        wrote = true;
                        break;
                    }
                    let _ = fs::remove_file(&tmp);
                    if attempt < 3 {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        }
        if !wrote {
            return Err(format!("Failed writing {}: {last_err}", dest.display()));
        }
        set_owner_only_file(&dest);
        if let Ok(mut prev) = self.last_hud_json.lock() {
            *prev = json;
        }
        Ok(true)
    }

    pub fn start_hud_state_writer(&self) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        if let Ok(mut slot) = self.hud_writer_tx.lock() {
            *slot = Some(tx);
        }
        let st = self.clone();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                std::thread::sleep(Duration::from_millis(25));
                while rx.try_recv().is_ok() {}
                let _ = st.write_hud_state_if_changed();
            }
        });
    }

    pub(crate) fn queue_hud_state_write(&self) {
        if let Ok(slot) = self.hud_writer_tx.lock()
            && let Some(tx) = slot.as_ref()
        {
            let _ = tx.try_send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_hud_state_if_changed_writes_deduplicates_and_updates() {
        let dir = std::env::temp_dir().join(format!("agy_hud_state_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        let state_path = store.hud_state_path();
        assert_eq!(state_path, dir.join("hud_state.json"));

        assert!(store.write_hud_state_if_changed().unwrap());
        assert!(state_path.is_file());
        let raw1 = fs::read_to_string(&state_path).unwrap();
        let snap1: HudSlimSnapshot = serde_json::from_str(&raw1).unwrap();
        assert!(snap1.focus.focus_text.is_empty());

        assert!(!store.write_hud_state_if_changed().unwrap());

        let _ = store
            .mutate_cockpit_focus(crate::agy_cockpit::CockpitFocusOpRequest {
                op: "set_focus".into(),
                text: "Ship file-synced HUD".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(store.write_hud_state_if_changed().unwrap());
        let raw2 = fs::read_to_string(&state_path).unwrap();
        let snap2: HudSlimSnapshot = serde_json::from_str(&raw2).unwrap();
        assert_eq!(snap2.focus.focus_text, "Ship file-synced HUD");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hud_slim_snapshot_serializes_exact_unread_contract_fields() {
        let dir = std::env::temp_dir().join(format!("agy_hud_unread_dto_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        if let Ok(mut g) = store.unread_state.lock() {
            g.unread_chats.push(UnreadChatRow {
                conversation_id: "5cca881b-test".to_string(),
                project_id: "proj-1".to_string(),
                label: "Find Neogestion Doc".to_string(),
                is_unread: true,
                marked_as_unread: true,
                last_user_view_time_ms: Some(1_798_559_081_698),
                last_modified_time_ms: Some(1_798_556_750_216),
                ..Default::default()
            });
        }
        let snap = store.build_hud_slim_snapshot().unwrap();
        assert_eq!(snap.unread_count, 1);
        let val = serde_json::to_value(&snap).unwrap();
        let row = &val["unread_chats"][0];
        assert_eq!(row["is_unread"], true);
        assert_eq!(row["marked_as_unread"], true);
        assert_eq!(row["last_user_view_time_ms"], 1_798_559_081_698i64);

        let _ = fs::remove_dir_all(&dir);
    }
}
