//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/store.rs
//!
//! 1. RESPONSIBILITY:
//!    - Core `CockpitStore` state container: `~/.agy-cockpit/cockpit.db` SQLite connection helpers, 256-bit `auth.token` & single-use UI launch tickets, RAM-only `LsPairing` session holder, legacy `ls_pairing` table scrubber, and SSE event broadcaster.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `CockpitStore`, `LsPairing`, `SseEvent`, `load_or_create_auth_token`, `default_cockpit_db_path`, RAM-only LS credential resolution, and LS digest diff emission.
//!    - Excludes: `.pbtxt` unread state correlation and `hud_state.json` snapshot persistence (`store_hud.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Hold `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` strictly in process RAM (`Mutex<Option<LsPairing>>`); never write them to `cockpit.db` or serialize/log raw nonces.
//!    - On `CockpitStore::init`, idempotently `DROP TABLE IF EXISTS ls_pairing` and `ls_pairings` (+ `VACUUM` when present) so no legacy token bytes remain on disk.
//! 4. DATA & MUTABILITY:
//!    - Thread-safe `Clone` handle backed by `Arc<Mutex<...>>` for ephemeral RAM state and short-lived WAL-mode `rusqlite::Connection` handles for local preferences/projects/asks.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and RAM-only nonce + legacy SQLite scrubbing unit tests.

use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::agy_annotations::AnnotationCache;
use crate::agy_cockpit::AgyCockpitHub;
use crate::agy_radar_parse::list_ls_conversations_paged;
use crate::agy_token_burn::{
    DEFAULT_ACTIVE_WINDOW_MINS, DEFAULT_CARBON_CHAT_CAP, TokenBurnCache, TokenBurnSnapshot,
    normalize_active_window_mins,
};
use crate::antigravity_bridge::BridgeHub;
use crate::antigravity_rpc::call_conversation_service;
use crate::platform::{fill_os_random, set_owner_only_dir, set_owner_only_file};
use crate::store_hud::CachedUnreadState;

pub use crate::store_hud::HudSlimSnapshot;

const MAX_RAM_LS_SLOTS: usize = 8;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LsPairingSlot {
    pub slot_key: String,
    pub ls_address: String,
    pub csrf_token: String,
    pub agy_project_id: String,
    pub updated_at_ms: u64,
}

impl fmt::Debug for LsPairingSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LsPairingSlot")
            .field("slot_key", &self.slot_key)
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("agy_project_id", &self.agy_project_id)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Ephemeral RAM-only holder for `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN`.
/// Intentionally omits `Serialize`/`Deserialize` and redacts `csrf_token` in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct LsPairing {
    pub ls_address: String,
    csrf_token: String,
    pub agy_project_id: String,
    pub updated_at_ms: u64,
    pub(crate) slots: Vec<LsPairingSlot>,
}

impl fmt::Debug for LsPairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LsPairing")
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("agy_project_id", &self.agy_project_id)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("slots_len", &self.slots.len())
            .finish()
    }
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
    pub(crate) db_path: PathBuf,
    pub(crate) cockpit: AgyCockpitHub,
    pub(crate) bridge: BridgeHub,
    pub(crate) ls_pairing: Arc<Mutex<Option<LsPairing>>>,
    pub(crate) token_burn: TokenBurnCache,
    pub(crate) annotations: AnnotationCache,
    pub(crate) unread_state: Arc<Mutex<CachedUnreadState>>,
    pub(crate) boot_id: Arc<str>,
    pub(crate) auth_token: Arc<str>,
    pub(crate) ui_cookie_token: Arc<str>,
    pub(crate) ui_tickets: Arc<Mutex<Vec<(String, u64)>>>,
    pub(crate) port: u16,
    sse_tx: broadcast::Sender<SseEvent>,
    pub(crate) last_hud_json: Arc<Mutex<String>>,
    last_ls_digest: Arc<Mutex<Option<u64>>>,
    pub(crate) hud_writer_tx: Arc<Mutex<Option<std::sync::mpsc::SyncSender<()>>>>,
}

fn generate_hex_token_32() -> String {
    let mut bytes = [0u8; 32];
    if !fill_os_random(&mut bytes) {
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
            ls_pairing: Arc::new(Mutex::new(None)),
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
        store.scrub_legacy_ls_pairing_tables()?;
        set_owner_only_file(&store.db_path);
        Ok(store)
    }

    /// Idempotently drops any legacy `ls_pairing` / `ls_pairings` tables from `cockpit.db`
    /// and compacts freed pages when a legacy table was present so zero token bytes remain on disk.
    fn scrub_legacy_ls_pairing_tables(&self) -> Result<(), String> {
        let conn = self.open_local_conn()?;
        let legacy_tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('ls_pairing', 'ls_pairings')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        conn.execute_batch(
            "DROP TABLE IF EXISTS ls_pairing;
             DROP TABLE IF EXISTS ls_pairings;",
        )
        .map_err(|e| format!("Failed scrubbing legacy ls_pairing tables: {e}"))?;
        if legacy_tables > 0 {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
        }
        Ok(())
    }

    /// Stores or updates the ephemeral `ConversationService` loopback address and CSRF nonce strictly in RAM.
    pub(crate) fn upsert_ls_pairing(
        &self,
        slot_key: &str,
        ls_address: &str,
        csrf_token: &str,
        agy_project_id: &str,
        updated_at_ms: u64,
    ) {
        let clean_addr = ls_address.trim();
        let clean_tok = csrf_token.trim();
        if clean_addr.is_empty() || clean_tok.is_empty() {
            return;
        }
        let Ok(mut guard) = self.ls_pairing.lock() else {
            return;
        };
        let mut slots = guard
            .as_ref()
            .map(|p| p.slots.clone())
            .unwrap_or_default();
        slots.retain(|s| s.slot_key != slot_key);
        slots.insert(
            0,
            LsPairingSlot {
                slot_key: slot_key.to_string(),
                ls_address: clean_addr.to_string(),
                csrf_token: clean_tok.to_string(),
                agy_project_id: agy_project_id.trim().to_string(),
                updated_at_ms,
            },
        );
        slots.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
        slots.truncate(MAX_RAM_LS_SLOTS);

        *guard = Some(LsPairing {
            ls_address: clean_addr.to_string(),
            csrf_token: clean_tok.to_string(),
            agy_project_id: agy_project_id.trim().to_string(),
            updated_at_ms,
            slots,
        });
    }

    /// Returns `(paired_projects_count, candidates[(ls_address, csrf_token, updated_at_ms)])` strictly from RAM.
    pub(crate) fn ls_pairing_candidates_for_status(&self) -> (usize, Vec<(String, String, u64)>) {
        let Ok(guard) = self.ls_pairing.lock() else {
            return (0, Vec::new());
        };
        let Some(pairing) = guard.as_ref() else {
            return (0, Vec::new());
        };
        let count = pairing.slots.len().max(1);
        let rows = pairing
            .slots
            .iter()
            .take(5)
            .map(|s| (s.ls_address.clone(), s.csrf_token.clone(), s.updated_at_ms))
            .collect();
        (count, rows)
    }

    /// Returns the freshest reachable `(ls_address, csrf_token)` held in process RAM (`Mutex<Option<LsPairing>>`).
    pub(crate) fn load_latest_ls_credentials(&self) -> Option<(String, String)> {
        let candidates: Vec<(String, String)> = {
            let guard = self.ls_pairing.lock().ok()?;
            let pairing = guard.as_ref()?;
            if pairing.slots.is_empty() {
                vec![(pairing.ls_address.clone(), pairing.csrf_token.clone())]
            } else {
                pairing
                    .slots
                    .iter()
                    .take(5)
                    .map(|s| (s.ls_address.clone(), s.csrf_token.clone()))
                    .collect()
            }
        };
        if candidates.len() <= 1 {
            return candidates.into_iter().next();
        }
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
                return Some((addr.clone(), tok.clone()));
            }
        }
        candidates.into_iter().next()
    }

    pub fn data_dir(&self) -> PathBuf {
        self.db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    /// Mints a short-lived (`30 s`) single-use launch ticket for opening standalone browser UI views
    /// without exposing `auth.token` in URLs or browser history.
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

    pub fn get_carbon_chat_cap(&self) -> usize {
        self.load_cockpit_prefs_map()
            .ok()
            .and_then(|m| {
                m.get("carbon_chat_cap")
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .map(|v| v.clamp(1, 10))
            .unwrap_or(DEFAULT_CARBON_CHAT_CAP)
    }

    pub fn get_active_window_mins(&self) -> u64 {
        self.load_cockpit_prefs_map()
            .ok()
            .and_then(|m| {
                m.get("active_window_mins")
                    .and_then(|v| v.parse::<u64>().ok())
            })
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
            entries.push(format!(
                "{id}|{title}|{tags}|{pinned}|{archived}|{run_state}"
            ));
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
    use crate::antigravity_bridge::BridgeHookRequest;

    fn file_contains_subslice(path: &Path, needle: &[u8]) -> bool {
        let Ok(bytes) = fs::read(path) else {
            return false;
        };
        bytes.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn ls_pairing_lives_strictly_in_ram_and_never_touches_sqlite() {
        let dir = env::temp_dir().join(format!(
            "agy_ram_only_nonce_test_{}_{}",
            std::process::id(),
            crate::agy_cockpit::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("cockpit.db");

        let secret_nonce = "ram-only-super-secret-csrf-nonce-998877";
        let store = CockpitStore::init(db_file.clone(), 4320).unwrap();
        store
            .handle_bridge_hook(BridgeHookRequest {
                event: "SessionStart".into(),
                conversation_id: "conv-ram-1".into(),
                ls_address: "localhost:61234".into(),
                csrf_token: secret_nonce.into(),
                agy_project_id: "proj-ram-1".into(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(
            store.load_latest_ls_credentials(),
            Some(("localhost:61234".to_string(), secret_nonce.to_string()))
        );

        let dbg = format!("{:?}", store.ls_pairing.lock().unwrap());
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(secret_nonce));

        let conn = store.open_local_read_conn().unwrap();
        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%ls_pairing%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(table_count, 0, "no ls_pairing table may exist in cockpit.db");
        drop(conn);

        assert!(!file_contains_subslice(&db_file, secret_nonce.as_bytes()));
        assert!(!file_contains_subslice(
            &dir.join("cockpit.db-wal"),
            secret_nonce.as_bytes()
        ));

        // Fresh process / store instance starts empty with zero persisted LS session credentials.
        let rebooted = CockpitStore::init(db_file, 4320).unwrap();
        assert_eq!(rebooted.load_latest_ls_credentials(), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_scrubs_legacy_ls_pairing_and_ls_pairings_tables_from_existing_db() {
        let dir = env::temp_dir().join(format!(
            "agy_scrub_legacy_ls_test_{}_{}",
            std::process::id(),
            crate::agy_cockpit::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("cockpit.db");
        let leaked_token = "legacy-persisted-csrf-token-to-scrub-445566";

        {
            let conn = Connection::open(&db_file).unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE ls_pairing (
                    id INTEGER PRIMARY KEY,
                    ls_address TEXT NOT NULL,
                    csrf_token TEXT NOT NULL
                 );
                 INSERT INTO ls_pairing (id, ls_address, csrf_token) VALUES (1, '127.0.0.1:50001', '{leaked_token}');
                 CREATE TABLE ls_pairings (
                    slot_key TEXT PRIMARY KEY,
                    ls_address TEXT NOT NULL,
                    csrf_token TEXT NOT NULL,
                    agy_project_id TEXT NOT NULL,
                    updated_at_ms INTEGER NOT NULL
                 );
                 INSERT INTO ls_pairings VALUES ('__default__', '127.0.0.1:50001', '{leaked_token}', 'p1', 123);"
            ))
            .unwrap();
        }
        assert!(file_contains_subslice(&db_file, leaked_token.as_bytes()));

        let store = CockpitStore::init(db_file.clone(), 4320).unwrap();
        assert_eq!(store.load_latest_ls_credentials(), None);

        let conn = store.open_local_read_conn().unwrap();
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('ls_pairing', 'ls_pairings')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0);
        drop(conn);

        assert!(
            !file_contains_subslice(&db_file, leaked_token.as_bytes()),
            "VACUUM scrub must purge legacy token bytes from cockpit.db"
        );
        assert!(!file_contains_subslice(
            &dir.join("cockpit.db-wal"),
            leaked_token.as_bytes()
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
