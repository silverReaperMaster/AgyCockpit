//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_hygiene_triage.rs
//!
//! 1. RESPONSIBILITY:
//!    - 4-hour idle Close-Triage candidate selector (`>= 1h` idle `DONE` & explicit `CHAT` threads), `sys-close-triage` Desktop HUD card synchronizer, and 1-click batch close / 4h snooze executor.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `SYS_CLOSE_TRIAGE_ASK_ID`, `CLOSE_TRIAGE_INTERVAL_MS`, `CLOSE_TRIAGE_IDLE_HOURS`, `CloseTriageState`, `CloseTriageActionRequest`, `max_closable_in_project`, `compute_close_triage_state`, `sync_close_triage_hud_card`, and `execute_close_triage`.
//!    - Excludes: `> 5h DONE` sweeping and periodic background tick (`agy_hygiene_sweep.rs`) and interactive single-thread mutations (`agy_hygiene.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Exempt `WORK`, `PLAN`, `WAIT`, `TODO`, `HOLD`, `INFO`, `keep`, `pinned`, `starred`, and `RUNNING` conversations from Close-Triage.
//!    - Enforce `max_closable_in_project` oldest-first so `Active` projects always preserve at least `1` newest visible top-level anchor chat.
//! 4. DATA & MUTABILITY:
//!    - Updates `cockpit.db::cockpit_asks` (`sys-close-triage`) and `cockpit_prefs` (`close_triage_next_due_ms`) and archives approved candidates via loopback `ConversationService`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `close_triage_floor_math_protects_active_projects` unit tests.

use std::collections::{HashMap, HashSet};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agy_catalog::{CockpitFullSnapshot, RadarThreadCard};
use crate::agy_cockpit::{AskTriageItem, CockpitProjectOverride, now_ms};
use crate::agy_radar_parse::{
    format_age_label, has_explicit_lifecycle_tag, list_ls_conversations_paged, parse_rfc3339_ms,
    parse_title_parts, status_badge_for, summaries_db_path,
};
use crate::agy_token_burn::{is_ls_child_conversation, load_summary_meta_map};
use crate::antigravity_rpc::call_conversation_service;
use crate::store::CockpitStore;

pub const SYS_CLOSE_TRIAGE_ASK_ID: &str = "sys-close-triage";
pub const CLOSE_TRIAGE_INTERVAL_MS: u64 = 4 * 3_600_000;
pub const CLOSE_TRIAGE_IDLE_HOURS: f64 = 1.0;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseTriageState {
    pub due: bool,
    pub interval_hours: u64,
    pub idle_threshold_mins: u64,
    pub next_due_ms: u64,
    pub candidates: Vec<RadarThreadCard>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloseTriageActionRequest {
    /// `"close_selected" | "close_all" | "snooze"`
    pub op: String,
    #[serde(default)]
    pub conversation_ids: Vec<String>,
    #[serde(default)]
    pub snooze_hours: Option<u64>,
}

/// Pure selector returning how many of a project's `eligible_count` (`>= 1h` idle `DONE`/`CHAT`)
/// rows can be offered for batch close without violating the Active-project `1-chat floor`.
pub fn max_closable_in_project(
    visible_in_project: usize,
    eligible_count: usize,
    is_active_project: bool,
) -> usize {
    let floor = usize::from(is_active_project);
    eligible_count.min(visible_in_project.saturating_sub(floor))
}

impl CockpitStore {
    /// Evaluates 4-hour close-triage candidates (`>= 1h` idle `DONE` & `CHAT` threads, `WORK`/`PLAN`/`TODO`/`HOLD` exempt, Active `1-chat floor` protected).
    pub(crate) fn compute_close_triage_state(
        &self,
        visible_convs: &[Value],
        overrides: &HashMap<String, CockpitProjectOverride>,
        disk_map: &HashMap<String, (String, String, bool)>,
        now: u64,
    ) -> CloseTriageState {
        let next_due_ms = self
            .load_cockpit_prefs_map()
            .ok()
            .and_then(|m| {
                m.get("close_triage_next_due_ms")
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(0);

        let summaries = load_summary_meta_map(&summaries_db_path());
        let mut visible_per_proj: HashMap<String, usize> = HashMap::new();
        let mut elig_by_proj: HashMap<String, Vec<RadarThreadCard>> = HashMap::new();

        for c in visible_convs {
            if is_ls_child_conversation(c, Some(&summaries)) {
                continue;
            }
            let cid = c.get("id").and_then(Value::as_str).unwrap_or("").trim();
            if cid.is_empty() {
                continue;
            }
            let pid = c
                .pointer("/metadata/projectId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("outside-of-project")
                .to_string();
            *visible_per_proj.entry(pid.clone()).or_insert(0) += 1;

            let pinned = c
                .pointer("/annotations/pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let starred = c
                .pointer("/annotations/starred")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_running = c
                .pointer("/state/runState")
                .and_then(Value::as_str)
                .unwrap_or("")
                == "RUN_STATE_RUNNING";
            if pinned || starred || is_running {
                continue;
            }
            let tags: Vec<String> = c
                .pointer("/annotations/tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let raw_title = c
                .pointer("/annotations/title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| c.pointer("/state/summary").and_then(Value::as_str))
                .unwrap_or("Untitled Session");
            let (code, topic) = parse_title_parts(raw_title, &tags);
            let is_keep = code == "KEEP" || tags.iter().any(|t| t == "keep");
            let is_closed = tags.iter().any(|t| t == "status:closed");
            let explicit_tag = has_explicit_lifecycle_tag(raw_title, &tags);
            let eligible_chat = code == "CHAT" && explicit_tag;
            if is_keep || is_closed || !(code == "DONE" || eligible_chat) {
                continue;
            }
            let update_ms = c
                .pointer("/state/updateTime")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);
            let age_hours = if update_ms > 0 && now > update_ms {
                (now - update_ms) as f64 / 3_600_000.0
            } else {
                0.0
            };
            if age_hours < CLOSE_TRIAGE_IDLE_HOURS {
                continue;
            }

            let disk_name = disk_map.get(&pid).map(|x| x.0.as_str()).unwrap_or("");
            let (proj_name, proj_icon, spine_hex, _, _) =
                Self::decorate_project_meta(&pid, disk_name, overrides);
            let badge = status_badge_for(&code).to_string();
            let full_title = format!("{proj_icon} {badge} {topic}");
            let unread = self.cached_unread_for(cid);

            elig_by_proj
                .entry(pid.clone())
                .or_default()
                .push(RadarThreadCard {
                    id: cid.to_string(),
                    project_id: pid,
                    proj_name,
                    proj_icon,
                    spine_hex,
                    status_code: code.clone(),
                    status_badge: badge,
                    topic,
                    full_title,
                    preview: String::new(),
                    ask_type: if code == "DONE" {
                        "Soft Done >= 1h".to_string()
                    } else {
                        "Idle Chat >= 1h".to_string()
                    },
                    age_label: format_age_label(update_ms, now),
                    pinned: false,
                    starred: false,
                    archived: false,
                    running: false,
                    has_error_tail: false,
                    update_time_ms: update_ms,
                    is_unread: unread.is_unread,
                    marked_as_unread: unread.marked_as_unread,
                    last_user_view_time_ms: unread.last_user_view_time_ms,
                });
        }

        let mut candidates = Vec::new();
        for (pid, mut list) in elig_by_proj {
            list.sort_by_key(|c| c.update_time_ms);
            let vis = visible_per_proj.get(&pid).copied().unwrap_or(0);
            let is_active_proj = overrides
                .get(&pid)
                .is_some_and(|ov| ov.lifecycle == "active");
            let take_n = max_closable_in_project(vis, list.len(), is_active_proj);
            candidates.extend(list.into_iter().take(take_n));
        }

        candidates.sort_by(|a, b| {
            (b.status_code == "DONE")
                .cmp(&(a.status_code == "DONE"))
                .then_with(|| a.update_time_ms.cmp(&b.update_time_ms))
        });

        let due = !candidates.is_empty() && now >= next_due_ms;
        CloseTriageState {
            due,
            interval_hours: 4,
            idle_threshold_mins: (CLOSE_TRIAGE_IDLE_HOURS * 60.0) as u64,
            next_due_ms,
            candidates,
        }
    }

    /// Idempotently mirrors the 4-hour Close-Triage prompt onto Desktop HUD (`sys-close-triage` in `cockpit_asks`) when due.
    pub(crate) fn sync_close_triage_hud_card(&self, triage: &CloseTriageState) -> bool {
        use rusqlite::OptionalExtension;
        let Ok(conn) = self.open_local_conn() else {
            return false;
        };
        let existing: Option<(String, String, String, String, String)> = conn
            .query_row(
                "SELECT status, project, question, context_line, triage_items_json FROM cockpit_asks WHERE ask_id = ?1",
                params![SYS_CLOSE_TRIAGE_ASK_ID],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .ok()
            .flatten();

        if triage.due && !triage.candidates.is_empty() {
            let n = triage.candidates.len();
            let question =
                format!("Close & archive {n} idle DONE/CHAT thread(s) (untouched >= 1h)?");
            let option_a = format!("Close All {n} & Archive (1-chat floor safe)");
            let option_b = "Snooze 4 Hours (Keep open)".to_string();
            let recommendation =
                "Option A — bubbles finished/Q&A rows down so active WORK stays on top".to_string();
            let triage_items: Vec<AskTriageItem> = triage
                .candidates
                .iter()
                .take(24)
                .map(|c| AskTriageItem {
                    id: c.id.clone(),
                    project_name: c.proj_name.clone(),
                    spine_hex: c.spine_hex.clone(),
                    status_code: c.status_code.clone(),
                    topic: c.topic.clone(),
                    age_label: c.age_label.clone(),
                })
                .collect();
            let triage_items_json =
                serde_json::to_string(&triage_items).unwrap_or_else(|_| "[]".to_string());
            let mut ctx_parts: Vec<String> = triage
                .candidates
                .iter()
                .take(3)
                .map(|c| {
                    format!(
                        "[{}] {} ({} {})",
                        c.proj_name, c.topic, c.status_code, c.age_label
                    )
                })
                .collect();
            if n > 3 {
                ctx_parts.push(format!("+{} more", n - 3));
            }
            let context_line = ctx_parts.join(" • ");

            let was_open = existing
                .as_ref()
                .is_some_and(|(st, _, _, _, _)| matches!(st.as_str(), "parked" | "pending"));
            if was_open
                && existing
                    .as_ref()
                    .is_some_and(|(_, proj, q, ctx, items_j)| {
                        proj == "System"
                            && q == &question
                            && ctx == &context_line
                            && items_j == &triage_items_json
                    })
            {
                return false;
            }

            let ts = now_ms() as i64;
            let _ = conn.execute(
                "INSERT INTO cockpit_asks
                 (ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms)
                 VALUES (?1, 'System', '', ?2, ?3, ?4, ?5, ?6, '', ?7, 'parked', '', '', ?8, 0)
                 ON CONFLICT(ask_id) DO UPDATE SET
                   project = 'System',
                   question = excluded.question,
                   option_a = excluded.option_a,
                   option_b = excluded.option_b,
                   recommendation = excluded.recommendation,
                   context_line = excluded.context_line,
                   triage_items_json = excluded.triage_items_json,
                   status = 'parked',
                   choice = '',
                   note = '',
                   resolved_at_ms = 0",
                params![
                    SYS_CLOSE_TRIAGE_ASK_ID,
                    question,
                    option_a,
                    option_b,
                    recommendation,
                    context_line,
                    triage_items_json,
                    ts
                ],
            );
            drop(conn);
            let ev = if was_open {
                "cockpit_updated"
            } else {
                "ask_opened"
            };
            self.emit(ev, "System", SYS_CLOSE_TRIAGE_ASK_ID);
            true
        } else if existing
            .as_ref()
            .is_some_and(|(st, _, _, _, _)| matches!(st.as_str(), "parked" | "pending"))
        {
            let ts = now_ms() as i64;
            let _ = conn.execute(
                "UPDATE cockpit_asks SET status = 'dismissed', resolved_at_ms = ?2 WHERE ask_id = ?1",
                params![SYS_CLOSE_TRIAGE_ASK_ID, ts],
            );
            drop(conn);
            self.emit("ask_resolved", "System", SYS_CLOSE_TRIAGE_ASK_ID);
            true
        } else {
            false
        }
    }

    /// Executes 1-click batch close (`close_selected` / `close_all`) or `snooze` (`4 h` default).
    pub fn execute_close_triage(
        &self,
        req: CloseTriageActionRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let now = now_ms();
        let op = req.op.trim();
        if op == "snooze" {
            let hrs = req.snooze_hours.unwrap_or(4).clamp(1, 24);
            let next_due = now + hrs * 3_600_000;
            let conn = self.open_local_conn()?;
            Self::set_cockpit_pref(&conn, "close_triage_next_due_ms", &next_due.to_string())?;
            let _ = conn.execute(
                "UPDATE cockpit_asks SET status = 'dismissed', choice = 'b', resolved_at_ms = ?2 WHERE ask_id = ?1",
                params![SYS_CLOSE_TRIAGE_ASK_ID, now as i64],
            );
            drop(conn);
            let _ = self.write_hud_state_if_changed();
            self.emit("ask_resolved", "System", SYS_CLOSE_TRIAGE_ASK_ID);
            return self.build_cockpit_snapshot(
                None,
                Some(format!("Snoozed idle close-triage check for {hrs}h")),
            );
        }

        if !matches!(op, "close_selected" | "close_all") {
            return Err(format!("Unsupported close_triage op '{op}'"));
        }

        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "Local ConversationService session is not connected yet".to_string())?;
        let overrides = self.load_cockpit_project_overrides()?;
        let convs = list_ls_conversations_paged(&ls_addr, &csrf, None, false, 5)?;
        let disk_map = HashMap::new();
        let triage = self.compute_close_triage_state(&convs, &overrides, &disk_map, now);

        let wanted: HashSet<String> = if op == "close_all" {
            triage.candidates.iter().map(|c| c.id.clone()).collect()
        } else {
            req.conversation_ids
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };

        let summaries = load_summary_meta_map(&summaries_db_path());
        let mut visible_per_proj: HashMap<String, usize> = HashMap::new();
        let mut conv_by_id: HashMap<String, &Value> = HashMap::new();
        for c in &convs {
            if is_ls_child_conversation(c, Some(&summaries)) {
                continue;
            }
            if let Some(cid) = c.get("id").and_then(Value::as_str) {
                let pid = c
                    .pointer("/metadata/projectId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("outside-of-project")
                    .to_string();
                *visible_per_proj.entry(pid).or_insert(0) += 1;
                conv_by_id.insert(cid.to_string(), c);
            }
        }

        let mut ordered_ids: Vec<(u64, String)> = wanted
            .into_iter()
            .filter_map(|cid| {
                let c = conv_by_id.get(&cid)?;
                let upd = c
                    .pointer("/state/updateTime")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_ms)
                    .unwrap_or(0);
                Some((upd, cid))
            })
            .collect();
        ordered_ids.sort_by_key(|(upd, _)| *upd);

        let mut closed_count = 0usize;
        let mut attempted_count = 0usize;
        let mut floor_kept = 0usize;

        for (_, cid) in ordered_ids {
            let Some(c) = conv_by_id.get(&cid) else {
                continue;
            };
            let pinned = c
                .pointer("/annotations/pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let starred = c
                .pointer("/annotations/starred")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_running = c
                .pointer("/state/runState")
                .and_then(Value::as_str)
                .unwrap_or("")
                == "RUN_STATE_RUNNING";
            if pinned || starred || is_running {
                continue;
            }
            let pid = c
                .pointer("/metadata/projectId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("outside-of-project")
                .to_string();
            let mut tags: Vec<String> = c
                .pointer("/annotations/tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if tags.iter().any(|t| t == "keep") {
                continue;
            }
            let raw_title = c
                .pointer("/annotations/title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| c.pointer("/state/summary").and_then(Value::as_str))
                .unwrap_or("Untitled Session");
            let (_, topic) = parse_title_parts(raw_title, &tags);
            let (_, proj_icon, _, _, _) = Self::decorate_project_meta(&pid, "", &overrides);
            tags.retain(|t| !t.starts_with("status:"));
            tags.push("status:closed".to_string());
            let new_title = format!("{proj_icon} {} {topic}", status_badge_for("DONE"));

            let is_active_proj = overrides
                .get(&pid)
                .is_some_and(|ov| ov.lifecycle == "active");
            let left = visible_per_proj.get(&pid).copied().unwrap_or(0);
            if is_active_proj && left <= 1 {
                floor_kept += 1;
                let _ = call_conversation_service(
                    &ls_addr,
                    &csrf,
                    "UpdateConversation",
                    &json!({
                        "conversationId": cid,
                        "annotations": { "title": new_title, "tags": tags, "archived": false }
                    }),
                    1200,
                );
                continue;
            }

            attempted_count += 1;
            if call_conversation_service(
                &ls_addr,
                &csrf,
                "UpdateConversation",
                &json!({
                    "conversationId": cid,
                    "annotations": { "title": new_title, "tags": tags, "archived": true }
                }),
                1200,
            )
            .is_ok()
            {
                closed_count += 1;
                if let Some(cnt) = visible_per_proj.get_mut(&pid) {
                    *cnt = cnt.saturating_sub(1);
                }
            }
        }

        if attempted_count > 0 && closed_count == 0 && floor_kept == 0 {
            return Err(
                "Failed to archive idle thread(s): ConversationService RPC did not succeed (session may have rotated)"
                    .to_string(),
            );
        }

        let next_due = now + CLOSE_TRIAGE_INTERVAL_MS;
        if let Ok(conn) = self.open_local_conn() {
            let _ =
                Self::set_cockpit_pref(&conn, "close_triage_next_due_ms", &next_due.to_string());
            let _ = conn.execute(
                "UPDATE cockpit_asks SET status = 'answered', choice = 'a', resolved_at_ms = ?2 WHERE ask_id = ?1",
                params![SYS_CLOSE_TRIAGE_ASK_ID, now as i64],
            );
        }
        let _ = self.write_hud_state_if_changed();
        self.emit("ask_resolved", "System", SYS_CLOSE_TRIAGE_ASK_ID);
        let msg = if floor_kept > 0 {
            format!(
                "Closed & archived {closed_count} thread(s) ({floor_kept} kept as 1-chat project anchor; next check in 4h)"
            )
        } else {
            format!("Closed & archived {closed_count} idle thread(s) (next check in 4h)")
        };
        self.build_cockpit_snapshot(None, Some(msg))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use serde_json::{Value, json};

    use super::{CloseTriageActionRequest, SYS_CLOSE_TRIAGE_ASK_ID, max_closable_in_project};
    use crate::agy_cockpit::{CockpitSeedRequest, now_ms};
    use crate::antigravity_bridge::BridgeHookRequest;
    use crate::store::CockpitStore;

    fn temp_store(tag: &str) -> (std::path::PathBuf, CockpitStore) {
        let dir = std::env::temp_dir().join(format!(
            "agy_triage_test_{tag}_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        (dir, store)
    }

    fn seed_open_triage_ask(store: &CockpitStore) {
        let conn = store.open_local_conn().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO cockpit_asks
             (ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms)
             VALUES (?1, 'System', '', 'Close 2 idle threads?', 'Close All 2', 'Snooze 4h', 'A', '', '', '[]', 'parked', '', '', ?2, 0)",
            rusqlite::params![SYS_CLOSE_TRIAGE_ASK_ID, now_ms() as i64],
        )
        .unwrap();
    }

    fn read_triage_status(store: &CockpitStore) -> Option<String> {
        let conn = store.open_local_read_conn().unwrap();
        conn.query_row(
            "SELECT status FROM cockpit_asks WHERE ask_id = ?1",
            rusqlite::params![SYS_CLOSE_TRIAGE_ASK_ID],
            |r| r.get::<_, String>(0),
        )
        .ok()
    }

    type MockRpcLog = Arc<Mutex<Vec<(String, Value)>>>;

    fn spawn_mock_ls(convs: Vec<Value>, fail_updates: bool) -> (String, MockRpcLog) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let recorded: MockRpcLog = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if header_end.is_none()
                                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                header_end = Some(pos + 4);
                                let hdrs = String::from_utf8_lossy(&buf[..pos]);
                                for line in hdrs.lines() {
                                    if let Some(v) = line
                                        .to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                    {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                            if let Some(he) = header_end
                                && buf.len() >= he + content_len
                            {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let raw = String::from_utf8_lossy(&buf);
                let first_line = raw.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let method = path.rsplit('/').next().unwrap_or("").to_string();
                let body_str = header_end
                    .and_then(|he| std::str::from_utf8(&buf[he..]).ok())
                    .unwrap_or("{}");
                let body_json: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                rec_clone.lock().unwrap().push((method.clone(), body_json));

                let (status, resp_body) = match method.as_str() {
                    "ListConversations" => (
                        "200 OK",
                        json!({ "conversations": convs, "nextPageToken": "" }).to_string(),
                    ),
                    "UpdateConversation" if fail_updates => (
                        "500 Internal Server Error",
                        json!({ "error": "csrf rotated" }).to_string(),
                    ),
                    "UpdateConversation" => ("200 OK", json!({ "ok": true }).to_string()),
                    _ => ("200 OK", json!({}).to_string()),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (addr, recorded)
    }

    #[test]
    fn close_triage_floor_math_protects_active_projects() {
        assert_eq!(max_closable_in_project(3, 2, true), 2);
        assert_eq!(max_closable_in_project(2, 2, true), 1);
        assert_eq!(max_closable_in_project(1, 1, true), 0);
        assert_eq!(max_closable_in_project(1, 1, false), 1);
    }

    #[test]
    fn snooze_dismisses_triage_card_even_when_ls_unpaired() {
        let (dir, store) = temp_store("snooze_unpaired");
        seed_open_triage_ask(&store);
        assert_eq!(read_triage_status(&store).as_deref(), Some("parked"));

        let res = store.execute_close_triage(CloseTriageActionRequest {
            op: "snooze".to_string(),
            conversation_ids: Vec::new(),
            snooze_hours: Some(4),
        });
        assert!(res.is_ok(), "snooze must succeed without LS pairing");
        assert_eq!(read_triage_status(&store).as_deref(), Some("dismissed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_all_fails_cleanly_when_ls_unpaired_and_init_dismisses_stale_triage() {
        let (dir, store) = temp_store("unpaired_and_reboot");
        seed_open_triage_ask(&store);

        let err = store
            .execute_close_triage(CloseTriageActionRequest {
                op: "close_all".to_string(),
                conversation_ids: Vec::new(),
                snooze_hours: None,
            })
            .unwrap_err();
        assert!(err.contains("not connected yet"));
        assert_eq!(read_triage_status(&store).as_deref(), Some("parked"));

        // Re-initializing CockpitStore on restart must clear stale sys-close-triage rows.
        let rebooted = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        assert_eq!(read_triage_status(&rebooted).as_deref(), Some("dismissed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabling_close_triage_config_immediately_dismisses_active_card() {
        let (dir, store) = temp_store("disable_config");
        seed_open_triage_ask(&store);

        store
            .seed_cockpit_config(CockpitSeedRequest {
                close_triage_enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(read_triage_status(&store).as_deref(), Some("dismissed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_all_archives_via_mock_ls_and_errors_when_all_updates_fail() {
        let old_time = "2020-01-01T00:00:00Z";
        let convs = vec![json!({
            "id": "conv-old-1",
            "metadata": { "projectId": "outside-of-project" },
            "annotations": {
                "title": "⚪ 💬[CHAT] Old Q&A",
                "tags": ["status:chat"],
                "archived": false
            },
            "state": { "updateTime": old_time, "runState": "RUN_STATE_IDLE" }
        })];

        // 1) Failing UpdateConversation must return Err and NOT mark ask answered.
        let (fail_addr, _) = spawn_mock_ls(convs.clone(), true);
        let (dir_fail, store_fail) = temp_store("mock_ls_fail");
        seed_open_triage_ask(&store_fail);
        store_fail
            .handle_bridge_hook(BridgeHookRequest {
                ls_address: fail_addr,
                csrf_token: "test-csrf".to_string(),
                ..Default::default()
            })
            .unwrap();
        let err = store_fail
            .execute_close_triage(CloseTriageActionRequest {
                op: "close_all".to_string(),
                conversation_ids: Vec::new(),
                snooze_hours: None,
            })
            .unwrap_err();
        assert!(err.contains("RPC did not succeed"));
        assert_eq!(read_triage_status(&store_fail).as_deref(), Some("parked"));
        let _ = std::fs::remove_dir_all(&dir_fail);

        // 2) Succeeding UpdateConversation archives the idle thread and marks ask answered.
        let (ok_addr, recorded) = spawn_mock_ls(convs, false);
        let (dir_ok, store_ok) = temp_store("mock_ls_ok");
        seed_open_triage_ask(&store_ok);
        store_ok
            .handle_bridge_hook(BridgeHookRequest {
                ls_address: ok_addr,
                csrf_token: "test-csrf".to_string(),
                ..Default::default()
            })
            .unwrap();
        let snap = store_ok
            .execute_close_triage(CloseTriageActionRequest {
                op: "close_all".to_string(),
                conversation_ids: Vec::new(),
                snooze_hours: None,
            })
            .unwrap();
        assert!(snap.ok);
        assert_eq!(read_triage_status(&store_ok).as_deref(), Some("answered"));
        let updates: Vec<_> = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "UpdateConversation")
            .cloned()
            .collect();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].1["conversationId"], "conv-old-1");
        assert_eq!(updates[0].1["annotations"]["archived"], true);
        let _ = std::fs::remove_dir_all(&dir_ok);
    }
}
