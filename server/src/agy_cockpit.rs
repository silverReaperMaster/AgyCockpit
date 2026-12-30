//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_cockpit.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Machine-local Antigravity Cockpit store (`~/.agy-cockpit/cockpit.db`), North-Star Focus Anchor,
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::store::CockpitStore;

static ASK_SEQ: AtomicU64 = AtomicU64::new(1);

pub const FOCUS_ANCHOR_TTL_MS: u64 = 12 * 60 * 60 * 1000;

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct AskResolutionSignal {
    pub status: String,
    pub choice: String,
    pub note: String,
}

#[derive(Default)]
struct CockpitHubInner {
    waiters: HashMap<String, oneshot::Sender<AskResolutionSignal>>,
    hud_child: Option<Child>,
}

/// Cloned in-memory holder embedded in `CockpitStore` for live `oneshot` `ask_architect` channels and optional `agy-hud` child lifecycle.
#[derive(Clone, Default)]
pub struct AgyCockpitHub {
    inner: Arc<Mutex<CockpitHubInner>>,
}

impl AgyCockpitHub {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Per-project local override stored in `local.db::cockpit_projects`.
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

fn normalize_ask_details(raw: &str) -> String {
    raw.replace("\\r\\n", "\n")
        .replace("\\n", "\n")
        .replace("\r\n", "\n")
        .trim()
        .chars()
        .take(900)
        .collect()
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

/// Incoming MCP / REST request from an agent calling `ask_architect`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskArchitectRequest {
    pub project: String,
    pub question: String,
    pub option_a: String,
    pub option_b: String,
    #[serde(default)]
    pub recommendation: String,
    #[serde(default)]
    pub context_line: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Structured sidebar close-triage candidate embedded in `sys-close-triage` cards so the Win32 HUD can paint native RGB project dots and per-row checkboxes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskTriageItem {
    pub id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub status_code: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub age_label: String,
}

/// Persisted / live `ask_architect` card rendered in Tab 1 (Radar & Asks) and expanded on Monitor-2 HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskArchitectCard {
    pub ask_id: String,
    /// `"live_ask" | "parked_ask" | "system_hygiene"`
    #[serde(default)]
    pub card_kind: String,
    pub project: String,
    pub proj_icon: String,
    pub spine_hex: String,
    pub conversation_id: String,
    pub question: String,
    pub option_a: String,
    pub option_b: String,
    pub recommendation: String,
    pub context_line: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub triage_items: Vec<AskTriageItem>,
    /// `"pending" | "parked" | "answered" | "dismissed"`
    pub status: String,
    pub choice: String,
    pub note: String,
    pub live_waiting: bool,
    pub created_at_ms: u64,
    pub resolved_at_ms: u64,
}

/// Resolution request posted when the architect clicks `[Option A]`, `[Option B]`, `[Park]`, or `[Dismiss]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskResolveRequest {
    pub ask_id: String,
    /// `"a" | "b" | "park" | "dismiss"`
    pub choice: String,
    #[serde(default)]
    pub note: String,
}

/// Structured tool result returned to the agent that called `ask_architect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskArchitectOutcome {
    pub ask_id: String,
    /// `"answered" | "parked" | "dismissed"`
    pub status: String,
    /// `"a" | "b" | ""`
    pub choice: String,
    pub option_chosen: String,
    pub note: String,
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
            UPDATE cockpit_asks SET status = 'dismissed' WHERE ask_id != 'sys-close-triage' AND status IN ('pending', 'parked');
            UPDATE cockpit_asks SET status = 'parked' WHERE ask_id = 'sys-close-triage' AND status = 'pending';",
        )
        .map_err(|e| format!("Failed initializing cockpit local.db tables: {e}"))?;
        // Idempotent additive migrations for existing ~/.agy-cockpit/cockpit.db files.
        let _ = conn.execute("ALTER TABLE cockpit_asks ADD COLUMN details TEXT NOT NULL DEFAULT ''", []);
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

    pub(crate) fn set_cockpit_pref(conn: &rusqlite::Connection, key: &str, val: &str) -> Result<(), String> {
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

    /// Seeds or updates machine-local Cockpit paths, settings, HUD coordinates, and project color/lifecycle overrides in `cockpit.db`.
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
            let elapsed = if !raw_focus_text.is_empty() && raw_started_ms > 0 && now >= raw_started_ms {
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
        let hud_minimized = prefs.get("hud_minimized").map(|s| s == "1").unwrap_or(false);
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

    /// Updates North-Star Focus Anchor, Recharge Break Timer, or Desktop HUD toggle.
    pub fn mutate_cockpit_focus(&self, req: CockpitFocusOpRequest) -> Result<CockpitFocusState, String> {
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

    /// Periodic 30-second watchdog: relaunches staged `~/.agy-cockpit/bin/agy-hud.exe` if `hud_enabled == true` and the singleton mutex is absent.
    pub fn hud_watchdog_tick(&self) {
        if let Ok(focus) = self.get_cockpit_focus_state()
            && focus.hud_enabled
            && !is_hud_mutex_alive()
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
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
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
                    '🔵' | '🟠' | '🔴' | '🟢' | '🟣' | '🟡' | '🟤' | '⚪' | '⚫' | '🩵' | '🩷' | '🩶'
                )
            {
                return ch.as_str().trim().to_string();
            }
            t.to_string()
        };
        let needle_clean = strip_emoji(clean);
        let needle_low = needle_clean.to_ascii_lowercase();

        // 1. Check local cockpit_projects overrides first (exact ID or display_name match).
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

        // 2. Check built-in generic default spine (e.g. `outside-of-project` -> Scratch).
        let (def_lbl, _, _) = crate::antigravity_bridge::resolve_default_project_spine(clean);
        if !def_lbl.is_empty() {
            return (clean.to_string(), def_lbl.to_string());
        }

        // 3. Check ~/.gemini/config/projects/*.json discovered projects.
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

        // 4. Fallback: store name directly so HUD name-matching still works.
        if clean.len() == 36 && clean.chars().filter(|&c| c == '-').count() == 4 {
            (clean.to_string(), clean.to_string())
        } else {
            (String::new(), needle_clean)
        }
    }

    fn decorate_ask_project(&self, raw_proj: &str) -> (String, String, String) {
        let needle = raw_proj.trim().to_ascii_lowercase();
        if needle == "system" || needle == "sidebar hygiene" {
            return (
                "Sidebar Hygiene".to_string(),
                "🧹".to_string(),
                "#14b8a6".to_string(),
            );
        }
        let overrides = self.load_cockpit_project_overrides().unwrap_or_default();
        for ov in overrides.values() {
            if ov.agy_project_id.eq_ignore_ascii_case(&needle)
                || (!ov.display_name.is_empty()
                    && ov.display_name.to_ascii_lowercase().contains(&needle))
            {
                let label = if ov.display_name.is_empty() {
                    raw_proj.trim().to_string()
                } else {
                    ov.display_name.clone()
                };
                let icon = if ov.color_icon.is_empty() {
                    "▫️".to_string()
                } else {
                    ov.color_icon.clone()
                };
                let hex = if ov.spine_hex.is_empty() {
                    "#38bdf8".to_string()
                } else {
                    ov.spine_hex.clone()
                };
                return (label, icon, hex);
            }
        }
        (
            if raw_proj.trim().is_empty() {
                "General".to_string()
            } else {
                raw_proj.trim().to_string()
            },
            "🔵".to_string(),
            "#38bdf8".to_string(),
        )
    }

    pub fn list_cockpit_asks(&self, include_resolved: bool) -> Result<Vec<AskArchitectCard>, String> {
        let conn = self.open_local_read_conn()?;
        let sql = if include_resolved {
            "SELECT ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms
             FROM cockpit_asks ORDER BY created_at_ms DESC LIMIT 30"
        } else {
            "SELECT ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms
             FROM cockpit_asks WHERE status IN ('pending', 'parked') ORDER BY created_at_ms DESC"
        };
        let live_ids: std::collections::HashSet<String> = self
            .cockpit
            .inner
            .lock()
            .map(|g| g.waiters.keys().cloned().collect())
            .unwrap_or_default();

        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?, r.get::<_, String>(10)?, r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, i64>(13)?.max(0) as u64, r.get::<_, i64>(14)?.max(0) as u64,
                ))
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            let (
                ask_id, raw_proj, conversation_id, question, option_a, option_b, recommendation,
                context_line, details, triage_items_json, status, choice, note, created_at_ms,
                resolved_at_ms,
            ) = row.map_err(|e| e.to_string())?;
            let is_hygiene = ask_id == crate::agy_hygiene::SYS_CLOSE_TRIAGE_ASK_ID;
            let (project, proj_icon, spine_hex) = if is_hygiene {
                ("Sidebar Hygiene".to_string(), "🧹".to_string(), "#14b8a6".to_string())
            } else {
                self.decorate_ask_project(&raw_proj)
            };
            let live_waiting = !is_hygiene && live_ids.contains(&ask_id);
            let card_kind = if is_hygiene {
                "system_hygiene".to_string()
            } else if live_waiting {
                "live_ask".to_string()
            } else {
                "parked_ask".to_string()
            };
            let details = normalize_ask_details(&details);
            let triage_items: Vec<AskTriageItem> =
                serde_json::from_str(&triage_items_json).unwrap_or_default();
            out.push(AskArchitectCard {
                ask_id, card_kind, project, proj_icon, spine_hex, conversation_id, question,
                option_a, option_b, recommendation, context_line, details, triage_items,
                status, choice, note, live_waiting, created_at_ms, resolved_at_ms,
            });
        }
        if !include_resolved {
            // Fire-First L1 priority: live waiting agent forks always preempt parked asks and system hygiene.
            out.sort_by(|a, b| {
                let rank = |k: &str| match k {
                    "live_ask" => 0,
                    "parked_ask" => 1,
                    "system_hygiene" => 2,
                    _ => 3,
                };
                rank(&a.card_kind)
                    .cmp(&rank(&b.card_kind))
                    .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            });
        }
        Ok(out)
    }

    pub(crate) fn open_ask_architect(
        &self,
        req: &AskArchitectRequest,
    ) -> Result<(AskArchitectCard, oneshot::Receiver<AskResolutionSignal>), String> {
        let q = req.question.trim();
        let a = req.option_a.trim();
        let b = req.option_b.trim();
        if q.is_empty() || a.is_empty() || b.is_empty() {
            return Err("question, option_a, and option_b are all required".to_string());
        }
        let details = normalize_ask_details(&req.details);
        let ts = now_ms();
        let seq = ASK_SEQ.fetch_add(1, Ordering::Relaxed);
        let ask_id = format!("ask-{ts:x}-{seq}");
        let conn = self.open_local_conn()?;
        conn.execute(
            "INSERT INTO cockpit_asks
             (ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', 'pending', '', '', ?10, 0)",
            params![
                ask_id,
                req.project.trim(),
                req.conversation_id.trim(),
                q,
                a,
                b,
                req.recommendation.trim(),
                req.context_line.trim(),
                details,
                ts as i64
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);

        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.cockpit.inner.lock() {
            guard.waiters.insert(ask_id.clone(), tx);
        }

        let (project, proj_icon, spine_hex) = self.decorate_ask_project(&req.project);
        let card = AskArchitectCard {
            ask_id: ask_id.clone(),
            card_kind: "live_ask".to_string(),
            project,
            proj_icon,
            spine_hex,
            conversation_id: req.conversation_id.trim().to_string(),
            question: q.to_string(),
            option_a: a.to_string(),
            option_b: b.to_string(),
            recommendation: req.recommendation.trim().to_string(),
            context_line: req.context_line.trim().to_string(),
            details,
            triage_items: Vec::new(),
            status: "pending".to_string(),
            choice: String::new(),
            note: String::new(),
            live_waiting: true,
            created_at_ms: ts,
            resolved_at_ms: 0,
        };
        self.emit_with_payload(
            "ask_opened",
            &req.project,
            &ask_id,
            Some(serde_json::to_value(&card).unwrap_or_else(|_| json!({}))),
        );
        Ok((card, rx))
    }

    pub(crate) fn park_ask_on_timeout(&self, card: &AskArchitectCard) -> Result<AskArchitectOutcome, String> {
        if let Ok(mut guard) = self.cockpit.inner.lock() {
            guard.waiters.remove(&card.ask_id);
        }
        let conn = self.open_local_conn()?;
        conn.execute(
            "UPDATE cockpit_asks SET status = 'parked' WHERE ask_id = ?1 AND status = 'pending'",
            params![card.ask_id],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.emit("cockpit_updated", &card.project, &card.ask_id);
        Ok(AskArchitectOutcome {
            ask_id: card.ask_id.clone(),
            status: "parked".to_string(),
            choice: String::new(),
            option_chosen: String::new(),
            note: "Architect did not respond within timeout (deep in focus or away); question is parked in Cockpit Radar & Asks.".to_string(),
        })
    }

    /// Resolves a live (`oneshot`) or parked `ask_architect` card from Tab 1 or Monitor-2 HUD.
    pub fn resolve_cockpit_ask(&self, req: AskResolveRequest) -> Result<AskArchitectCard, String> {
        let ask_id = req.ask_id.trim();
        let norm_choice = req.choice.trim().to_ascii_lowercase();
        if ask_id == crate::agy_hygiene::SYS_CLOSE_TRIAGE_ASK_ID {
            let op = if norm_choice == "a" { "close_all" } else { "snooze" };
            let _ = self.execute_close_triage(crate::agy_hygiene::CloseTriageActionRequest {
                op: op.to_string(),
                conversation_ids: Vec::new(),
                snooze_hours: Some(4),
            })?;
            return Ok(self
                .list_cockpit_asks(true)?
                .into_iter()
                .find(|c| c.ask_id == ask_id)
                .unwrap_or_else(|| AskArchitectCard {
                    ask_id: ask_id.to_string(),
                    card_kind: "system_hygiene".to_string(),
                    project: "Sidebar Hygiene".to_string(),
                    spine_hex: "#14b8a6".to_string(),
                    status: if norm_choice == "a" { "answered" } else { "dismissed" }.to_string(),
                    choice: norm_choice,
                    ..AskArchitectCard::default()
                }));
        }
        let new_status = match norm_choice.as_str() {
            "a" | "b" => "answered",
            "park" => "parked",
            "dismiss" => "dismissed",
            other => return Err(format!("Unsupported ask choice '{other}' (expected a|b|park|dismiss)")),
        };
        let ts = now_ms();
        let conn = self.open_local_conn()?;
        let changed = conn
            .execute(
                "UPDATE cockpit_asks
                 SET status = ?2, choice = ?3, note = ?4, resolved_at_ms = ?5
                 WHERE ask_id = ?1",
                params![
                    ask_id,
                    new_status,
                    if matches!(norm_choice.as_str(), "a" | "b") { &norm_choice } else { "" },
                    req.note.trim(),
                    ts as i64
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("Unknown ask_id '{ask_id}'"));
        }
        drop(conn);

        if let Ok(mut guard) = self.cockpit.inner.lock()
            && let Some(tx) = guard.waiters.remove(ask_id)
        {
            let _ = tx.send(AskResolutionSignal {
                status: new_status.to_string(),
                choice: norm_choice.clone(),
                note: req.note.trim().to_string(),
            });
        }

        let updated = self
            .list_cockpit_asks(true)?
            .into_iter()
            .find(|c| c.ask_id == ask_id)
            .ok_or_else(|| format!("Resolved ask '{ask_id}' missing"))?;

        self.emit_with_payload(
            "ask_resolved",
            &updated.project,
            ask_id,
            Some(serde_json::to_value(&updated).unwrap_or_else(|_| json!({}))),
        );
        Ok(updated)
    }
}

/// Non-blocking async orchestration holding open `ask_architect` on a Tokio `oneshot` channel without occupying `spawn_blocking` threads.
pub async fn ask_architect_async(
    store: CockpitStore,
    req: AskArchitectRequest,
) -> Result<AskArchitectOutcome, String> {
    let timeout_secs = req.timeout_secs.unwrap_or(90).clamp(2, 300);
    let st_open = store.clone();
    let req_clone = req.clone();
    let (card, rx) = tokio::task::spawn_blocking(move || st_open.open_ask_architect(&req_clone))
        .await
        .map_err(|e| format!("ask_architect join error: {e}"))??;

    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(sig)) => {
            let option_chosen = match sig.choice.as_str() {
                "a" => card.option_a.clone(),
                "b" => card.option_b.clone(),
                _ => String::new(),
            };
            Ok(AskArchitectOutcome {
                ask_id: card.ask_id,
                status: sig.status,
                choice: sig.choice,
                option_chosen,
                note: sig.note,
            })
        }
        _ => {
            let st_park = store.clone();
            tokio::task::spawn_blocking(move || st_park.park_ask_on_timeout(&card))
                .await
                .map_err(|e| format!("ask_architect park join error: {e}"))?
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

#[cfg(windows)]
fn is_hud_mutex_alive() -> bool {
    use std::ffi::c_void;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenMutexW(dwDesiredAccess: u32, bInheritHandle: i32, lpName: *const u16) -> *mut c_void;
        fn CloseHandle(hObject: *mut c_void) -> i32;
    }
    let wide: Vec<u16> = "Local\\AgyCockpitMonitor2HudSingleton"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr());
        if h.is_null() {
            false
        } else {
            let _ = CloseHandle(h);
            true
        }
    }
}

#[cfg(not(windows))]
fn is_hud_mutex_alive() -> bool {
    false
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

        // Backdate focus_started_ms by 5 days (> 12h TTL)
        let five_days_ago = now_ms().saturating_sub(5 * 24 * 60 * 60 * 1000);
        let conn = store.open_local_conn().unwrap();
        CockpitStore::set_cockpit_pref(&conn, "focus_started_ms", &five_days_ago.to_string()).unwrap();
        drop(conn);

        let expired = store.get_cockpit_focus_state().unwrap();
        assert!(expired.focus_text.is_empty());
        assert!(expired.focus_project.is_empty());
        assert_eq!(expired.focus_started_ms, 0);
        assert_eq!(expired.focus_elapsed_mins, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
