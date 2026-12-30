//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/store.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Machine-local `CockpitStore` (`~/.agy-cockpit/cockpit.db`), SSE broadcaster, LS pairing store,
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::agy_annotations::{
    AnnotationCache, ResolvedUnreadState, UnreadChatRow, annotations_dir_path, compute_is_unread,
};
use crate::agy_cockpit::{AgyCockpitHub, AskArchitectCard, CockpitFocusState};
use crate::agy_radar_parse::{list_ls_conversations_paged, summaries_db_path};
use crate::agy_todos::CockpitTodosSnapshot;
use crate::agy_token_burn::{
    ActiveCarbonChat, DEFAULT_ACTIVE_WINDOW_MINS, DEFAULT_CARBON_CHAT_CAP, HudTokenBurnDto,
    TokenBurnCache, TokenBurnSnapshot, load_summary_meta_map, normalize_active_window_mins,
};
use crate::antigravity_bridge::{BridgeHub, resolve_default_project_spine};
use crate::antigravity_rpc::call_conversation_service;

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
    pub active_chats: Vec<ActiveCarbonChat>,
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
struct CachedUnreadState {
    by_id: HashMap<String, ResolvedUnreadState>,
    unread_chats: Vec<UnreadChatRow>,
    waiting_chats: Vec<UnreadChatRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SseEvent {
    pub kind: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

#[derive(Clone)]
pub struct CockpitStore {
    db_path: PathBuf,
    pub(crate) cockpit: AgyCockpitHub,
    pub(crate) bridge: BridgeHub,
    pub(crate) token_burn: TokenBurnCache,
    pub(crate) annotations: AnnotationCache,
    unread_state: Arc<Mutex<CachedUnreadState>>,
    pub(crate) boot_id: Arc<str>,
    pub(crate) auth_token: Arc<str>,
    pub(crate) ui_cookie_token: Arc<str>,
    pub(crate) ui_tickets: Arc<Mutex<Vec<(String, u64)>>>,
    pub(crate) port: u16,
    sse_tx: broadcast::Sender<SseEvent>,
    last_hud_json: Arc<Mutex<String>>,
    last_ls_digest: Arc<Mutex<Option<u64>>>,
    hud_writer_tx: Arc<Mutex<Option<std::sync::mpsc::SyncSender<()>>>>,
}

#[cfg(unix)]
pub(crate) fn set_owner_only_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub(crate) fn set_owner_only_dir(_path: &Path) {}

#[cfg(unix)]
pub(crate) fn set_owner_only_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub(crate) fn set_owner_only_file(_path: &Path) {}

fn generate_hex_token_32() -> String {
    let mut bytes = [0u8; 32];
    let mut filled = false;

    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = fs::File::open("/dev/urandom")
            && f.read_exact(&mut bytes).is_ok()
        {
            filled = true;
        }
    }

    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut std::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status == 0 {
            filled = true;
        }
    }

    if !filled {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id();
        for i in 0..4 {
            let mut h = RandomState::new().build_hasher();
            h.write_u128(nanos);
            h.write_u32(pid);
            h.write_usize(i);
            let chunk = h.finish().to_le_bytes();
            bytes[i * 8..(i + 1) * 8].copy_from_slice(&chunk);
        }
    }

    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn load_or_create_auth_token(base_dir: &Path) -> Result<String, String> {
    let token_path = base_dir.join("auth.token");
    if let Ok(existing) = fs::read_to_string(&token_path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            set_owner_only_file(&token_path);
            return Ok(trimmed.to_string());
        }
    }
    fs::create_dir_all(base_dir)
        .map_err(|e| format!("Failed creating {}: {e}", base_dir.display()))?;
    set_owner_only_dir(base_dir);
    let token = generate_hex_token_32();
    let tmp = base_dir.join(format!("auth.token.tmp.{}", std::process::id()));
    fs::write(&tmp, token.as_bytes())
        .map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    set_owner_only_file(&tmp);
    if fs::rename(&tmp, &token_path).is_err() {
        fs::write(&token_path, token.as_bytes())
            .map_err(|e| format!("Failed writing {}: {e}", token_path.display()))?;
        let _ = fs::remove_file(&tmp);
    }
    set_owner_only_file(&token_path);
    Ok(token)
}

pub fn default_cockpit_db_path() -> PathBuf {
    if let Ok(custom) = env::var("AGY_COCKPIT_DB")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".agy-cockpit").join("cockpit.db")
}

impl CockpitStore {
    pub fn init(db_path: PathBuf, port: u16) -> Result<Self, String> {
        let parent = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
        set_owner_only_dir(parent);
        let auth_token: Arc<str> = Arc::from(load_or_create_auth_token(parent)?);
        let ui_cookie_token: Arc<str> = Arc::from(crate::antigravity_bridge::sha256_hex(
            format!("agy-cockpit-ui-cookie-v1:{auth_token}").as_bytes(),
        ));

        let boot_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let boot_id: Arc<str> = Arc::from(format!("{boot_nanos:x}-{:x}", std::process::id()));
        let (sse_tx, _) = broadcast::channel(256);

        let store = Self {
            db_path,
            cockpit: AgyCockpitHub::new(),
            bridge: BridgeHub::new(),
            token_burn: TokenBurnCache::new(),
            annotations: AnnotationCache::new(),
            unread_state: Arc::new(Mutex::new(CachedUnreadState::default())),
            boot_id,
            auth_token,
            ui_cookie_token,
            ui_tickets: Arc::new(Mutex::new(Vec::new())),
            port,
            sse_tx,
            last_hud_json: Arc::new(Mutex::new(String::new())),
            last_ls_digest: Arc::new(Mutex::new(None)),
            hud_writer_tx: Arc::new(Mutex::new(None)),
        };
        store.init_cockpit_schema()?;
        store.init_ls_pairing_schema()?;
        set_owner_only_file(&store.db_path);
        Ok(store)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    /// Mints a short-lived (30s) single-use launch ticket for opening standalone browser UI views
    /// without ever exposing `auth.token` in URLs or browser history.
    pub fn issue_ui_ticket(&self) -> String {
        let now = crate::agy_cockpit::now_ms();
        let ticket = generate_hex_token_32();
        if let Ok(mut guard) = self.ui_tickets.lock() {
            guard.retain(|(_, exp)| now < *exp);
            while guard.len() >= 32 {
                guard.remove(0);
            }
            guard.push((ticket.clone(), now + 30_000));
        }
        ticket
    }

    /// Validates and consumes a single-use browser launch ticket using constant-time comparison.
    pub fn consume_ui_ticket(&self, candidate: &str) -> bool {
        let trimmed = candidate.trim();
        if trimmed.len() < 32 {
            return false;
        }
        let now = crate::agy_cockpit::now_ms();
        let Ok(mut guard) = self.ui_tickets.lock() else {
            return false;
        };
        guard.retain(|(_, exp)| now < *exp);
        let cand_bytes = trimmed.as_bytes();
        let mut matched_idx: Option<usize> = None;
        for (i, (stored, _)) in guard.iter().enumerate() {
            let sb = stored.as_bytes();
            if sb.len() == cand_bytes.len() {
                let mut diff = 0u8;
                for (&a, &b) in sb.iter().zip(cand_bytes.iter()) {
                    diff |= a ^ b;
                }
                if diff == 0 && matched_idx.is_none() {
                    matched_idx = Some(i);
                }
            }
        }
        if let Some(idx) = matched_idx {
            guard.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn recent_renames_path(&self) -> PathBuf {
        self.data_dir().join("recent-renames.json")
    }

    pub(crate) fn open_local_conn(&self) -> Result<Connection, String> {
        let conn = Connection::open(&self.db_path)
            .map_err(|e| format!("Failed opening {}: {e}", self.db_path.display()))?;
        let _ = conn.busy_timeout(Duration::from_millis(2500));
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(conn)
    }

    pub(crate) fn open_local_read_conn(&self) -> Result<Connection, String> {
        self.open_local_conn()
    }

    fn init_ls_pairing_schema(&self) -> Result<(), String> {
        let conn = self.open_local_conn()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ls_pairings (
                slot_key TEXT PRIMARY KEY,
                ls_address TEXT NOT NULL DEFAULT '',
                csrf_token TEXT NOT NULL DEFAULT '',
                agy_project_id TEXT NOT NULL DEFAULT '',
                updated_at_ms INTEGER NOT NULL DEFAULT 0
            );",
        )
        .map_err(|e| format!("Failed initializing ls_pairings table: {e}"))?;
        Ok(())
    }

    /// Returns the freshest reachable `(ls_address, csrf_token)` stored in `ls_pairings`.
    pub(crate) fn load_latest_ls_credentials(&self) -> Result<Option<(String, String)>, String> {
        let conn = self.open_local_read_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT ls_address, csrf_token FROM ls_pairings
                 WHERE ls_address != '' AND csrf_token != ''
                 ORDER BY updated_at_ms DESC LIMIT 5",
            )
            .map_err(|e| e.to_string())?;
        let candidates: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();

        for (addr, tok) in &candidates {
            if call_conversation_service(
                addr,
                tok,
                "ListConversations",
                &json!({ "pageSize": 1 }),
                500,
            )
            .is_ok()
            {
                return Ok(Some((addr.clone(), tok.clone())));
            }
        }
        Ok(candidates.into_iter().next())
    }

    pub fn get_carbon_chat_cap(&self) -> usize {
        self.load_cockpit_prefs_map()
            .ok()
            .and_then(|m| m.get("carbon_chat_cap").and_then(|v| v.parse::<usize>().ok()))
            .map(|v| v.clamp(1, 10))
            .unwrap_or(DEFAULT_CARBON_CHAT_CAP)
    }

    pub fn get_active_window_mins(&self) -> u64 {
        self.load_cockpit_prefs_map()
            .ok()
            .and_then(|m| m.get("active_window_mins").and_then(|v| v.parse::<u64>().ok()))
            .map(normalize_active_window_mins)
            .unwrap_or(DEFAULT_ACTIVE_WINDOW_MINS)
    }

    pub fn set_active_window_mins(&self, window_mins: u64) -> Result<TokenBurnSnapshot, String> {
        let norm = normalize_active_window_mins(window_mins);
        let conn = self.open_local_conn()?;
        Self::set_cockpit_pref(&conn, "active_window_mins", &norm.to_string())?;
        drop(conn);
        let cap = self.get_carbon_chat_cap();
        let (snap, _) = self.token_burn.refresh_default(cap, norm);
        self.emit("token_burn_updated", "global", "token_burn");
        Ok(snap)
    }

    pub fn set_carbon_chat_cap(&self, cap: usize) -> Result<TokenBurnSnapshot, String> {
        let clamped = cap.clamp(1, 10);
        let conn = self.open_local_conn()?;
        Self::set_cockpit_pref(&conn, "carbon_chat_cap", &clamped.to_string())?;
        drop(conn);
        let win_mins = self.get_active_window_mins();
        let (snap, _) = self.token_burn.refresh_default(clamped, win_mins);
        self.emit("token_burn_updated", "global", "token_burn");
        Ok(snap)
    }

    pub fn get_token_burn_snapshot(&self, force_refresh: bool) -> TokenBurnSnapshot {
        let cap = self.get_carbon_chat_cap();
        let win_mins = self.get_active_window_mins();
        if !force_refresh
            && let Some(cached) = self.token_burn.latest()
            && cached.guardrail.carbon_chat_cap == cap
            && cached.guardrail.active_window_mins == win_mins
        {
            return cached;
        }
        let (snap, changed) = self.token_burn.refresh_default(cap, win_mins);
        if changed {
            self.emit("token_burn_updated", "global", "token_burn");
        }
        snap
    }

    /// Incrementally updates `.pbtxt` read/unread state correlated against read-only `conversation_summaries.db`.
    /// Pass `Some(ids)` on targeted `ReadDirectoryChangesW` hits so only the modified `.pbtxt` file(s) are stat'd.
    /// Pass `None` on boot / overflow / periodic sync to sweep modified `.pbtxt` entries via `(len, mtime_ns)`.
    pub(crate) fn refresh_unread_state(&self, dirty_ids: Option<&[String]>) -> bool {
        let ann_dir = annotations_dir_path();
        match dirty_ids {
            Some(ids) => self.annotations.refresh_dirty(&ann_dir, ids),
            None => self.annotations.refresh_all_dir(&ann_dir),
        }
        let summaries = load_summary_meta_map(&summaries_db_path());
        let ann_map = self.annotations.snapshot_map();

        let mut by_id: HashMap<String, ResolvedUnreadState> = HashMap::with_capacity(summaries.len());
        let mut unread_chats: Vec<UnreadChatRow> = Vec::new();
        let mut waiting_chats: Vec<UnreadChatRow> = Vec::new();

        for (cid, meta) in &summaries {
            let ann = ann_map.get(cid).copied().unwrap_or_default();
            let archived = meta.archived || ann.archived;
            let is_cli = meta.source == "CORTEX_TRAJECTORY_SOURCE_CLI"
                || meta.project_id == "default-cli-project";
            // UI / scheduled Desktop chats with an annotation `.pbtxt` and >=1 step that have never
            // been opened yet lack `last_user_view_time` (protobuf default 0 -> unread once idle).
            let effective_view_ns = ann.last_user_view_time_ns.or_else(|| {
                (ann.file_exists && !is_cli && meta.step_count > 0).then_some(0)
            });
            let is_unread = if meta.is_child || archived || is_cli || (meta.is_running && !ann.marked_as_unread) {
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

    /// Evaluates live read/unread state directly against `(len, mtime_ns)`-cached `.pbtxt` + summary metadata
    /// (used by auto-archive safety guards so stale cache state can never archive a newly unread chat).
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

    pub fn refresh_token_burn_tick(&self) -> (TokenBurnSnapshot, bool) {
        let unread_changed = self.refresh_unread_state(None);
        let cap = self.get_carbon_chat_cap();
        let win_mins = self.get_active_window_mins();
        let (snap, changed) = self.token_burn.refresh_default(cap, win_mins);
        if changed || unread_changed {
            self.emit("token_burn_updated", "global", "token_burn");
        }
        (snap, changed || unread_changed)
    }

    pub fn has_sse_subscribers(&self) -> bool {
        self.sse_tx.receiver_count() > 0
    }

    /// Always derives from `self.db_path.parent()` so unit tests using temp DB dirs stay 100% isolated from `~/.agy-cockpit/hud_state.json`.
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
    fn load_recent_renames(&self, now_ms: u64) -> std::collections::HashMap<String, String> {
        const TTL_MS: u64 = 600_000; // 10 minutes
        let mut out = std::collections::HashMap::new();
        let path = self.recent_renames_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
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

        let proj_map: std::collections::HashMap<&str, (&str, &str)> = fast
            .projects
            .iter()
            .map(|p| (p.agy_project_id.as_str(), (p.name.as_str(), p.spine_hex.as_str())))
            .collect();

        let recent_renames = self.load_recent_renames(crate::agy_cockpit::now_ms());

        let (unread_by_id, mut unread_chats, mut waiting_chats) = self
            .unread_state
            .lock()
            .map(|g| (g.by_id.clone(), g.unread_chats.clone(), g.waiting_chats.clone()))
            .unwrap_or_default();

        let mut active_chats: Vec<ActiveCarbonChat> = latest_burn
            .map(|b| b.active_chats)
            .unwrap_or_default();

        let decorate_proj = |pid: &str, label: &str, project_name: &mut String, spine_hex: &mut String| {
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
                // Coalesce rapid bursts within 25 ms into a single atomic write.
                std::thread::sleep(Duration::from_millis(25));
                while rx.try_recv().is_ok() {}
                let _ = st.write_hud_state_if_changed();
            }
        });
    }

    fn queue_hud_state_write(&self) {
        if let Ok(slot) = self.hud_writer_tx.lock()
            && let Some(tx) = slot.as_ref()
        {
            let _ = tx.try_send(());
        }
    }

    /// Lightweight LS conversation digest diff (runs only when SSE clients are subscribed); emits `cockpit_updated` only on real changes.
    pub fn check_ls_digest_and_emit(&self) -> bool {
        if !self.has_sse_subscribers() {
            return false;
        }
        let Some((ls_addr, csrf)) = self.resolve_ls_creds() else {
            return false;
        };
        let Ok(convs) = list_ls_conversations_paged(&ls_addr, &csrf, None, false, 2) else {
            return false;
        };
        let mut entries: Vec<String> = Vec::with_capacity(convs.len());
        for c in &convs {
            let id = c.get("id").and_then(Value::as_str).unwrap_or("");
            let title = c
                .pointer("/annotations/title")
                .and_then(Value::as_str)
                .unwrap_or("");
            let pinned = c
                .pointer("/annotations/pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let archived = c
                .pointer("/annotations/archived")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let run_state = c
                .pointer("/state/runState")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tags = c
                .pointer("/annotations/tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            entries.push(format!("{id}|{title}|{tags}|{pinned}|{archived}|{run_state}"));
        }
        entries.sort();

        let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
        for line in &entries {
            for b in line.as_bytes() {
                digest ^= u64::from(*b);
                digest = digest.wrapping_mul(0x0100_0000_01b3);
            }
            digest ^= u64::from(b'\n');
            digest = digest.wrapping_mul(0x0100_0000_01b3);
        }

        let changed = {
            let Ok(mut guard) = self.last_ls_digest.lock() else {
                return false;
            };
            match *guard {
                Some(prev) if prev == digest => false,
                Some(_) => {
                    *guard = Some(digest);
                    true
                }
                None => {
                    *guard = Some(digest);
                    false
                }
            }
        };
        if changed {
            self.emit("cockpit_updated", "", "ls_sync");
        }
        changed
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<SseEvent> {
        self.sse_tx.subscribe()
    }

    pub fn server_hello_event(&self) -> SseEvent {
        SseEvent {
            kind: "server_hello".to_string(),
            project: String::new(),
            path: String::new(),
            payload: Some(json!({
                "boot_id": &*self.boot_id,
                "port": self.port,
                "version": env!("CARGO_PKG_VERSION"),
            })),
        }
    }

    pub(crate) fn emit(&self, kind: &str, project: &str, path: &str) {
        self.emit_with_payload(kind, project, path, None);
    }

    pub(crate) fn emit_with_payload(
        &self,
        kind: &str,
        project: &str,
        path: &str,
        payload: Option<Value>,
    ) {
        let _ = self.sse_tx.send(SseEvent {
            kind: kind.to_string(),
            project: project.to_string(),
            path: path.to_string(),
            payload,
        });
        if matches!(
            kind,
            "cockpit_updated"
                | "token_burn_updated"
                | "ask_opened"
                | "ask_resolved"
                | "hud_visibility"
                | "bridge_sessions_updated"
        ) {
            self.queue_hud_state_write();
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

        // Identical snapshot is skipped cleanly.
        assert!(!store.write_hud_state_if_changed().unwrap());

        // Mutating focus triggers a fresh atomic rewrite.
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
