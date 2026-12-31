//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_cockpit.rs
//!
//! 1. RESPONSIBILITY:
//!    - Machine-local Cockpit schema (`cockpit_prefs`, `cockpit_projects`, `cockpit_asks`), settings/project overrides, North-Star Focus Anchor (`12 h` TTL), Main Priority Project, Recharge Break Timer, and `agy-hud` child watchdog.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `AgyCockpitHub`, `CockpitProjectOverride`, `CockpitSeedRequest`, `CockpitFocusState`, `CockpitFocusOpRequest`, `seed_cockpit_config`, `get_cockpit_focus_state`, `mutate_cockpit_focus`, and HUD process spawning.
//!    - Excludes: `ask_architect` Option A/B broker & `oneshot` resolution (`agy_asks.rs`, re-exported here for callers).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Reject `..` path traversal and non-Markdown extensions in `todos_path`.
//!    - Never persist `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, or Google OAuth tokens into `cockpit.db`.
//!    - Delegate OS-specific HUD mutex probes and `CREATE_NO_WINDOW` flags strictly to `crate::platform`.
//! 4. DATA & MUTABILITY:
//!    - Persists non-sensitive UI preferences and project overrides in `cockpit.db`; holds `hud_child` and `ask_architect` `oneshot` waiters inside `Arc<Mutex<CockpitHubInner>>`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and Focus Anchor `12 h` TTL expiry unit tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::platform::{configure_no_window_command, is_hud_mutex_alive};
use crate::store::CockpitStore;

pub use crate::agy_asks::{
    AskArchitectCard, AskArchitectOutcome, AskArchitectRequest, AskResolutionSignal,
    AskResolveRequest, AskTriageItem, ask_architect_async,
};

pub const FOCUS_ANCHOR_TTL_MS: u64 = 12 * 60 * 60 * 1000;

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Default)]
pub(crate) struct CockpitHubInner {
    pub waiters: HashMap<String, oneshot::Sender<AskResolutionSignal>>,
    pub hud_child: Option<Child>,
}

/// Cloned in-memory holder embedded in `CockpitStore` for live `oneshot` `ask_architect` channels and optional `agy-hud` child lifecycle.
#[derive(Clone, Default)]
pub struct AgyCockpitHub {
    pub(crate) inner: Arc<Mutex<CockpitHubInner>>,
}

impl AgyCockpitHub {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Per-project local override stored in `cockpit.db::cockpit_projects`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitProjectOverride {
    pub agy_project_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub color_icon: String,
    #[serde(default)]
    pub spine_hex: String,
    /// `"active" | "parked" | "unused" | "auto"`
    #[serde(default)]
    pub lifecycle: String,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// Request payload for `POST /api/cockpit/config` local seeding & settings updates.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CockpitSeedRequest {
    #[serde(default)]
    pub todos_path: Option<String>,
    #[serde(default)]
    pub todo_cap: Option<usize>,
    #[serde(default)]
    pub auto_archive_done: Option<bool>,
    #[serde(default)]
    pub close_triage_enabled: Option<bool>,
    #[serde(default)]
    pub hud_x: Option<i32>,
    #[serde(default)]
    pub hud_y: Option<i32>,
    #[serde(default)]
    pub hud_minimized: Option<bool>,
    #[serde(default)]
    pub projects: Vec<CockpitProjectOverride>,
}

/// Live North-Star Focus Anchor, Main Priority Project, Recharge Break Timer, Settings, and Desktop HUD status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitFocusState {
    pub todos_path: String,
    #[serde(default = "default_todo_cap_val")]
    pub todo_cap: usize,
    #[serde(default)]
    pub auto_archive_done: bool,
    #[serde(default)]
    pub close_triage_enabled: bool,
    pub focus_text: String,
    pub focus_project: String,
    pub focus_started_ms: u64,
    pub focus_elapsed_mins: u64,
    #[serde(default)]
    pub main_project_id: String,
    #[serde(default)]
    pub main_project_name: String,
    pub recharge_active: bool,
    pub recharge_label: String,
    pub recharge_started_ms: u64,
    pub recharge_target_ms: u64,
    pub recharge_remaining_secs: i64,
    pub recharge_over_target: bool,
    pub hud_enabled: bool,
    #[serde(default)]
    pub hud_minimized: bool,
    pub hud_process_running: bool,
    #[serde(default)]
    pub hud_pos_configured: bool,
    pub hud_x: i32,
    pub hud_y: i32,
}

fn default_todo_cap_val() -> usize {
    crate::agy_todos::TODO_ACTIVE_CAP
}

/// Mutation payload for Focus Anchor, Main Priority Project, Recharge Timer (`[+15m Finish Key]`), and `[Monitor-2 HUD: ON/OFF]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CockpitFocusOpRequest {
    /// `"set_focus" | "clear_focus" | "set_main_project" | "clear_main_project" | "timer_start" | "timer_plus_15m" | "timer_stop" | "set_hud"`
    pub op: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub minutes: Option<u64>,
    #[serde(default)]
    pub hud_enabled: Option<bool>,
}

impl CockpitStore {
    pub(crate) fn init_cockpit_schema(&self) -> Result<(), String> {
        let conn = self.open_local_conn()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cockpit_prefs (
                key TEXT PRIMARY KEY,
                val TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS cockpit_projects (
                agy_project_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL DEFAULT '',
                color_icon TEXT NOT NULL DEFAULT '',
                spine_hex TEXT NOT NULL DEFAULT '',
                lifecycle TEXT NOT NULL DEFAULT 'auto',
                workspace_path TEXT NOT NULL DEFAULT '',
                updated_at_ms INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS cockpit_asks (
                ask_id TEXT PRIMARY KEY,
                project TEXT NOT NULL,
                conversation_id TEXT NOT NULL DEFAULT '',
                question TEXT NOT NULL,
                option_a TEXT NOT NULL,
                option_b TEXT NOT NULL,
                recommendation TEXT NOT NULL DEFAULT '',
                context_line TEXT NOT NULL DEFAULT '',
                details TEXT NOT NULL DEFAULT '',
                triage_items_json TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'pending',
                choice TEXT NOT NULL DEFAULT '',
                note TEXT NOT NULL DEFAULT '',
                created_at_ms INTEGER NOT NULL,
                resolved_at_ms INTEGER NOT NULL DEFAULT 0
            );
            UPDATE cockpit_asks SET status = 'dismissed' WHERE status IN ('pending', 'parked');",
        )
        .map_err(|e| format!("Failed initializing cockpit.db tables: {e}"))?;
        let _ = conn.execute(
            "ALTER TABLE cockpit_asks ADD COLUMN details TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE cockpit_asks ADD COLUMN triage_items_json TEXT NOT NULL DEFAULT '[]'",
            [],
        );
        Ok(())
    }

    pub(crate) fn load_cockpit_prefs_map(&self) -> Result<HashMap<String, String>, String> {
        let conn = self.open_local_read_conn()?;
        let mut stmt = conn
            .prepare("SELECT key, val FROM cockpit_prefs")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut map = HashMap::new();
        for row in rows {
            let (k, v) = row.map_err(|e| e.to_string())?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub(crate) fn set_cockpit_pref(
        conn: &rusqlite::Connection,
        key: &str,
        val: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO cockpit_prefs (key, val) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET val = excluded.val",
            params![key, val],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn load_cockpit_project_overrides(
        &self,
    ) -> Result<HashMap<String, CockpitProjectOverride>, String> {
        let conn = self.open_local_read_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT agy_project_id, display_name, color_icon, spine_hex, lifecycle, workspace_path, updated_at_ms
                 FROM cockpit_projects",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CockpitProjectOverride {
                    agy_project_id: r.get(0)?,
                    display_name: r.get(1)?,
                    color_icon: r.get(2)?,
                    spine_hex: r.get(3)?,
                    lifecycle: r.get(4)?,
                    workspace_path: r.get(5)?,
                    updated_at_ms: r.get::<_, i64>(6)?.max(0) as u64,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        for r in rows {
            let item = r.map_err(|e| e.to_string())?;
            out.insert(item.agy_project_id.clone(), item);
        }
        Ok(out)
    }

    fn validate_todos_path(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let p = std::path::Path::new(trimmed);
        if p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("todos_path must not contain '..' path traversal segments".to_string());
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "md" | "markdown") {
            return Err("todos_path must point to a .md or .markdown file".to_string());
        }
        Ok(trimmed.to_string())
    }

    /// Seeds or updates machine-local Cockpit paths, settings, HUD coordinates, and project overrides in `cockpit.db`.
    pub fn seed_cockpit_config(&self, req: CockpitSeedRequest) -> Result<CockpitFocusState, String> {
        let conn = self.open_local_conn()?;
        if let Some(tp) = &req.todos_path {
            let validated = Self::validate_todos_path(tp)?;
            Self::set_cockpit_pref(&conn, "todos_path", &validated)?;
            if !validated.is_empty() {
                crate::agy_todos::ensure_starter_todos_file(std::path::Path::new(&validated));
            }
        }
        if let Some(cap) = req.todo_cap {
            Self::set_cockpit_pref(&conn, "todo_cap", &cap.clamp(5, 200).to_string())?;
        }
        if let Some(aa) = req.auto_archive_done {
            Self::set_cockpit_pref(&conn, "auto_archive_done", if aa { "1" } else { "0" })?;
        }
        if let Some(ct) = req.close_triage_enabled {
            Self::set_cockpit_pref(&conn, "close_triage_enabled", if ct { "1" } else { "0" })?;
            if !ct {
                let _ = conn.execute(
                    "UPDATE cockpit_asks SET status = 'dismissed', resolved_at_ms = ?2 WHERE ask_id = ?1 AND status IN ('pending', 'parked')",
                    params![crate::agy_hygiene_triage::SYS_CLOSE_TRIAGE_ASK_ID, now_ms() as i64],
                );
            }
        }
        if let Some(x) = req.hud_x {
            Self::set_cockpit_pref(&conn, "hud_x", &x.to_string())?;
            Self::set_cockpit_pref(&conn, "hud_pos_configured", "1")?;
        }
        if let Some(y) = req.hud_y {
            Self::set_cockpit_pref(&conn, "hud_y", &y.to_string())?;
            Self::set_cockpit_pref(&conn, "hud_pos_configured", "1")?;
        }
        if let Some(m) = req.hud_minimized {
            Self::set_cockpit_pref(&conn, "hud_minimized", if m { "1" } else { "0" })?;
        }
        let ts = now_ms() as i64;
        for p in &req.projects {
            let pid = p.agy_project_id.trim();
            if pid.is_empty() {
                continue;
            }
            let lifecycle = if p.lifecycle.trim().is_empty() {
                "auto"
            } else {
                p.lifecycle.trim()
            };
            conn.execute(
                "INSERT INTO cockpit_projects (agy_project_id, display_name, color_icon, spine_hex, lifecycle, workspace_path, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(agy_project_id) DO UPDATE SET
                   display_name = CASE WHEN excluded.display_name != '' THEN excluded.display_name ELSE cockpit_projects.display_name END,
                   color_icon = CASE WHEN excluded.color_icon != '' THEN excluded.color_icon ELSE cockpit_projects.color_icon END,
                   spine_hex = CASE WHEN excluded.spine_hex != '' THEN excluded.spine_hex ELSE cockpit_projects.spine_hex END,
                   lifecycle = CASE WHEN excluded.lifecycle != 'auto' OR cockpit_projects.lifecycle = '' THEN excluded.lifecycle ELSE cockpit_projects.lifecycle END,
                   workspace_path = CASE WHEN excluded.workspace_path != '' THEN excluded.workspace_path ELSE cockpit_projects.workspace_path END,
                   updated_at_ms = excluded.updated_at_ms",
                params![
                    pid,
                    p.display_name.trim(),
                    p.color_icon.trim(),
                    p.spine_hex.trim(),
                    lifecycle,
                    p.workspace_path.trim(),
                    ts
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        drop(conn);
        if req.close_triage_enabled == Some(false) {
            let _ = self.write_hud_state_if_changed();
            self.emit(
                "ask_resolved",
                "System",
                crate::agy_hygiene_triage::SYS_CLOSE_TRIAGE_ASK_ID,
            );
        }
        self.emit("cockpit_updated", "", "config");
        self.get_cockpit_focus_state()
    }

    pub fn get_cockpit_focus_state(&self) -> Result<CockpitFocusState, String> {
        let prefs = self.load_cockpit_prefs_map()?;
        let now = now_ms();
        let raw_focus_text = prefs.get("focus_text").cloned().unwrap_or_default();
        let raw_focus_project = prefs.get("focus_project").cloned().unwrap_or_default();
        let main_project_id = prefs.get("main_project_id").cloned().unwrap_or_default();
        let main_project_name = prefs.get("main_project_name").cloned().unwrap_or_default();
        let raw_started_ms = prefs
            .get("focus_started_ms")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let focus_expired = !raw_focus_text.is_empty()
            && (raw_started_ms == 0 || now.saturating_sub(raw_started_ms) > FOCUS_ANCHOR_TTL_MS);
        let (focus_text, focus_project, focus_started_ms, focus_elapsed_mins) = if focus_expired {
            (String::new(), String::new(), 0, 0)
        } else {
            let elapsed =
                if !raw_focus_text.is_empty() && raw_started_ms > 0 && now >= raw_started_ms {
                    (now - raw_started_ms) / 60_000
                } else {
                    0
                };
            (raw_focus_text, raw_focus_project, raw_started_ms, elapsed)
        };

        let recharge_started_ms = prefs
            .get("recharge_started_ms")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let recharge_target_ms = prefs
            .get("recharge_target_ms")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let recharge_active = recharge_target_ms > 0;
        let recharge_remaining_secs = if recharge_active {
            ((recharge_target_ms as i128 - now as i128) / 1000) as i64
        } else {
            0
        };
        let recharge_over_target = recharge_active && now >= recharge_target_ms;
        let recharge_label = prefs
            .get("recharge_label")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Recharge Break • Ready to review agent progress?".to_string());

        let hud_enabled = prefs.get("hud_enabled").map(|s| s == "1").unwrap_or(false);
        let hud_minimized = prefs
            .get("hud_minimized")
            .map(|s| s == "1")
            .unwrap_or(false);
        let hud_pos_configured = prefs
            .get("hud_pos_configured")
            .map(|s| s == "1")
            .unwrap_or_else(|| prefs.contains_key("hud_x") && prefs.contains_key("hud_y"));
        let hud_x = prefs
            .get("hud_x")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        let hud_y = prefs
            .get("hud_y")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);

        let todo_cap = prefs
            .get("todo_cap")
            .and_then(|v| v.parse::<usize>().ok())
            .map(|v| v.clamp(5, 200))
            .unwrap_or(crate::agy_todos::TODO_ACTIVE_CAP);
        let auto_archive_done = prefs
            .get("auto_archive_done")
            .map(|s| s == "1")
            .unwrap_or(false);
        let close_triage_enabled = prefs
            .get("close_triage_enabled")
            .map(|s| s == "1")
            .unwrap_or(false);

        let configured_todos = prefs
            .get("todos_path")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let todos_path = configured_todos.unwrap_or_else(|| {
            if let Ok(env_tp) = std::env::var("AGY_COCKPIT_TODOS")
                && !env_tp.trim().is_empty()
            {
                return env_tp.trim().to_string();
            }
            let def = self.data_dir().join("TODOS.md");
            crate::agy_todos::ensure_starter_todos_file(&def);
            def.to_string_lossy().into_owned()
        });

        let hud_process_running = is_hud_mutex_alive()
            || self
                .cockpit
                .inner
                .lock()
                .ok()
                .map(|mut g| {
                    if let Some(child) = g.hud_child.as_mut() {
                        match child.try_wait() {
                            Ok(None) => true,
                            _ => {
                                g.hud_child = None;
                                false
                            }
                        }
                    } else {
                        false
                    }
                })
                .unwrap_or(false);

        Ok(CockpitFocusState {
            todos_path,
            todo_cap,
            auto_archive_done,
            close_triage_enabled,
            focus_text,
            focus_project,
            focus_started_ms,
            focus_elapsed_mins,
            main_project_id,
            main_project_name,
            recharge_active,
            recharge_label,
            recharge_started_ms,
            recharge_target_ms,
            recharge_remaining_secs,
            recharge_over_target,
            hud_enabled,
            hud_minimized,
            hud_process_running,
            hud_pos_configured,
            hud_x,
            hud_y,
        })
    }

    /// Updates North-Star Focus Anchor, Main Priority Project, Recharge Break Timer, or Desktop HUD toggle.
    pub fn mutate_cockpit_focus(
        &self,
        req: CockpitFocusOpRequest,
    ) -> Result<CockpitFocusState, String> {
        let conn = self.open_local_conn()?;
        let now = now_ms();
        match req.op.trim() {
            "set_focus" => {
                let clean = req.text.trim();
                if clean.is_empty() {
                    return Err("Focus anchor text cannot be empty".to_string());
                }
                Self::set_cockpit_pref(&conn, "focus_text", clean)?;
                Self::set_cockpit_pref(&conn, "focus_project", req.project.trim())?;
                Self::set_cockpit_pref(&conn, "focus_started_ms", &now.to_string())?;
            }
            "clear_focus" => {
                Self::set_cockpit_pref(&conn, "focus_text", "")?;
                Self::set_cockpit_pref(&conn, "focus_project", "")?;
                Self::set_cockpit_pref(&conn, "focus_started_ms", "0")?;
            }
            "set_main_project" => {
                let raw = req.project.trim();
                if raw.is_empty() {
                    return Err("project name or project_id is required".to_string());
                }
                let (resolved_id, resolved_name) = self.resolve_main_project_identity(raw);
                Self::set_cockpit_pref(&conn, "main_project_id", &resolved_id)?;
                Self::set_cockpit_pref(&conn, "main_project_name", &resolved_name)?;
            }
            "clear_main_project" => {
                Self::set_cockpit_pref(&conn, "main_project_id", "")?;
                Self::set_cockpit_pref(&conn, "main_project_name", "")?;
            }
            "timer_start" => {
                let mins = req.minutes.unwrap_or(45).clamp(1, 360);
                let target = now + mins * 60_000;
                let label = if req.text.trim().is_empty() {
                    "Recharge Break • Ready to review agent progress?"
                } else {
                    req.text.trim()
                };
                Self::set_cockpit_pref(&conn, "recharge_started_ms", &now.to_string())?;
                Self::set_cockpit_pref(&conn, "recharge_target_ms", &target.to_string())?;
                Self::set_cockpit_pref(&conn, "recharge_label", label)?;
            }
            "timer_plus_15m" => {
                let cur_target: u64 = conn
                    .query_row(
                        "SELECT val FROM cockpit_prefs WHERE key = 'recharge_target_ms'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let base = cur_target.max(now);
                let next_target = base + 15 * 60_000;
                if cur_target == 0 {
                    Self::set_cockpit_pref(&conn, "recharge_started_ms", &now.to_string())?;
                }
                Self::set_cockpit_pref(&conn, "recharge_target_ms", &next_target.to_string())?;
            }
            "timer_stop" => {
                Self::set_cockpit_pref(&conn, "recharge_started_ms", "0")?;
                Self::set_cockpit_pref(&conn, "recharge_target_ms", "0")?;
            }
            "set_hud" => {
                let enable = req.hud_enabled.unwrap_or(true);
                Self::set_cockpit_pref(&conn, "hud_enabled", if enable { "1" } else { "0" })?;
                drop(conn);
                self.sync_hud_process(enable);
                let st = self.get_cockpit_focus_state()?;
                self.emit_with_payload(
                    "hud_visibility",
                    "",
                    if enable { "on" } else { "off" },
                    Some(serde_json::to_value(&st).unwrap_or_else(|_| json!({}))),
                );
                return Ok(st);
            }
            other => return Err(format!("Unsupported focus/timer op '{other}'")),
        }
        drop(conn);
        let st = self.get_cockpit_focus_state()?;
        self.emit_with_payload(
            "cockpit_updated",
            "",
            req.op.trim(),
            Some(serde_json::to_value(&st).unwrap_or_else(|_| json!({}))),
        );
        Ok(st)
    }

    pub fn has_live_ask_waiters(&self) -> bool {
        self.cockpit
            .inner
            .lock()
            .map(|g| !g.waiters.is_empty())
            .unwrap_or(false)
    }

    pub fn ensure_hud_running_if_enabled(&self) {
        self.sync_hud_process(true);
    }

    /// Periodic 30-second watchdog: relaunches staged `~/.agy-cockpit/bin/agy-hud` if `hud_enabled == true` and not running.
    pub fn hud_watchdog_tick(&self) {
        if let Ok(focus) = self.get_cockpit_focus_state()
            && focus.hud_enabled
            && !focus.hud_process_running
        {
            self.sync_hud_process(true);
        }
    }

    fn sync_hud_process(&self, enable: bool) {
        let Ok(mut guard) = self.cockpit.inner.lock() else {
            return;
        };
        if !enable {
            if let Some(mut child) = guard.hud_child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
        if is_hud_mutex_alive() {
            return;
        }
        if let Some(child) = guard.hud_child.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        if let Some(hud_bin) = locate_hud_binary() {
            let mut cmd = Command::new(hud_bin);
            cmd.env("AGY_COCKPIT_PORT", self.port.to_string())
                .env("AGY_COCKPIT_DB", self.data_dir().join("cockpit.db"))
                .env("AGY_COCKPIT_HUD_STATE", self.hud_state_path());
            configure_no_window_command(&mut cmd);
            if let Ok(child) = cmd.spawn() {
                guard.hud_child = Some(child);
            }
        }
    }

    /// Resolves a user- or agent-supplied project name or UUID into canonical `(project_id, display_name)`.
    fn resolve_main_project_identity(&self, raw: &str) -> (String, String) {
        let clean = raw.trim();
        let strip_emoji = |s: &str| -> String {
            let t = s.trim();
            let mut ch = t.chars();
            if let Some(first) = ch.next()
                && matches!(
                    first,
                    '🔵' | '🟠'
                        | '🔴'
                        | '🟢'
                        | '🟣'
                        | '🟡'
                        | '🟤'
                        | '⚪'
                        | '⚫'
                        | '🩵'
                        | '🩷'
                        | '🩶'
                )
            {
                return ch.as_str().trim().to_string();
            }
            t.to_string()
        };
        let needle_clean = strip_emoji(clean);
        let needle_low = needle_clean.to_ascii_lowercase();

        let overrides = self.load_cockpit_project_overrides().unwrap_or_default();
        for ov in overrides.values() {
            let ov_name = strip_emoji(&ov.display_name);
            if ov.agy_project_id.eq_ignore_ascii_case(clean)
                || (!ov_name.is_empty() && ov_name.eq_ignore_ascii_case(&needle_clean))
            {
                let label = if !ov_name.is_empty() {
                    ov_name
                } else {
                    let (def_lbl, _, _) =
                        crate::antigravity_bridge::resolve_default_project_spine(&ov.agy_project_id);
                    if def_lbl.is_empty() {
                        clean.to_string()
                    } else {
                        def_lbl.to_string()
                    }
                };
                return (ov.agy_project_id.clone(), label);
            }
        }

        let (def_lbl, _, _) = crate::antigravity_bridge::resolve_default_project_spine(clean);
        if !def_lbl.is_empty() {
            return (clean.to_string(), def_lbl.to_string());
        }

        for (pid, name, _ws, _sidecar) in crate::agy_radar_parse::discover_disk_projects() {
            let dname = strip_emoji(&name);
            if pid.eq_ignore_ascii_case(clean)
                || (!dname.is_empty()
                    && (dname.eq_ignore_ascii_case(&needle_clean)
                        || dname.to_ascii_lowercase().contains(&needle_low)))
            {
                let label = if dname.is_empty() { pid.clone() } else { dname };
                return (pid, label);
            }
        }

        if clean.len() == 36 && clean.chars().filter(|&c| c == '-').count() == 4 {
            (clean.to_string(), clean.to_string())
        } else {
            (String::new(), needle_clean)
        }
    }
}

fn locate_hud_binary() -> Option<PathBuf> {
    let shadow_dir = crate::hotswap::agy_cockpit_bin_dir();
    if let Some(staged) = crate::hotswap::stage_hud_if_available(&shadow_dir) {
        return Some(staged);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let sibling = dir.join(crate::hotswap::HUD_BIN_NAME);
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_anchor_keeps_fresh_and_expires_after_ttl() {
        let dir = std::env::temp_dir().join(format!(
            "agy_cockpit_focus_ttl_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();

        let fresh = store
            .mutate_cockpit_focus(CockpitFocusOpRequest {
                op: "set_focus".to_string(),
                text: "Ship HUD fix".to_string(),
                project: "AgyCockpit".to_string(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(fresh.focus_text, "Ship HUD fix");
        assert_eq!(fresh.focus_project, "AgyCockpit");

        let five_days_ago = now_ms().saturating_sub(5 * 24 * 60 * 60 * 1000);
        let conn = store.open_local_conn().unwrap();
        CockpitStore::set_cockpit_pref(&conn, "focus_started_ms", &five_days_ago.to_string())
            .unwrap();
        drop(conn);

        let expired = store.get_cockpit_focus_state().unwrap();
        assert!(expired.focus_text.is_empty());
        assert!(expired.focus_project.is_empty());
        assert_eq!(expired.focus_started_ms, 0);
        assert_eq!(expired.focus_elapsed_mins, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
