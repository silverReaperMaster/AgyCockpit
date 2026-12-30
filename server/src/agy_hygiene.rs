//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_hygiene.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Antigravity Left-Sidebar hygiene mutations: 1-click thread pin/hold/done, Active/Park project toggling, and 1-chat-floor `> 5h DONE` sweeper.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agy_catalog::{CockpitFullSnapshot, RadarThreadCard};
use crate::agy_cockpit::{AskTriageItem, CockpitProjectOverride, CockpitSeedRequest, now_ms};
use crate::agy_radar_parse::{
    format_age_label, has_explicit_lifecycle_tag, list_ls_conversations_paged, parse_rfc3339_ms,
    parse_rfc3339_ns, parse_title_parts, status_badge_for, summaries_db_path,
};
use crate::agy_todos::{TodosMutateRequest, mutate_todos_with_cap};
use crate::agy_token_burn::{is_ls_child_conversation, load_summary_meta_map};
use crate::antigravity_rpc::call_conversation_service;
use crate::store::CockpitStore;

pub const SYS_CLOSE_TRIAGE_ASK_ID: &str = "sys-close-triage";
pub const CLOSE_TRIAGE_INTERVAL_MS: u64 = 4 * 3_600_000; // 4 hours
pub const CLOSE_TRIAGE_IDLE_HOURS: f64 = 1.0; // >= 1h untouched
pub const AUTO_SINK_DONE_HOURS: f64 = 5.0; // > 5h untouched Stage-1 DONE auto-sinks

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetChatStatusRequest {
    pub conversation_id: String,
    /// `"work" | "plan" | "wait" | "chat" | "todo" | "hold" | "info" | "done" | "closed"`
    pub status: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub keep: Option<bool>,
    #[serde(default)]
    pub no_archive: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThreadMutationRequest {
    pub conversation_id: String,
    /// `"toggle_pin" | "hold" | "todo" | "info" | "done" | "close" | "work" | "plan" | "wait" | "archive" | "unarchive"`
    pub action: String,
}

fn infer_wait_from_mode(old_title: &str, tags: &[String]) -> &'static str {
    if tags.iter().any(|t| t == "wait_from:work") {
        return "work";
    }
    if tags.iter().any(|t| t == "wait_from:plan") {
        return "plan";
    }
    if tags.iter().any(|t| t == "wait_from:chat") {
        return "chat";
    }
    match parse_title_parts(old_title, tags).0.as_str() {
        "WORK" => "work",
        "PLAN" => "plan",
        "CHAT" => "chat",
        _ => "plan",
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectLifecycleRequest {
    pub agy_project_id: String,
    /// `"active" | "parked" | "unused" | "auto"`
    pub lifecycle: String,
}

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

#[derive(Debug, Clone, Copy)]
pub struct SweepCandidate {
    pub is_done: bool,
    pub is_closed: bool,
    pub pinned: bool,
    pub starred: bool,
    pub is_keep: bool,
    pub is_unread: bool,
    pub is_idle: bool,
    pub age_hours: f64,
    pub is_active_project: bool,
    pub remaining_visible_in_project: usize,
}

/// Pure testable decision helper enforcing Stage-2 `status:closed` immediate archive,
/// Stage-1 `> 5h DONE` auto-sink sweep, unread safety guard, and the `1-chat floor` on `Active` projects.
pub fn should_sweep_done_chat(cand: SweepCandidate) -> (bool, bool) {
    let eligible_by_state = cand.is_closed || (cand.is_done && cand.age_hours > AUTO_SINK_DONE_HOURS);
    if !(eligible_by_state
        && !cand.pinned
        && !cand.starred
        && !cand.is_keep
        && !cand.is_unread
        && cand.is_idle)
    {
        return (false, false);
    }
    if cand.is_active_project && cand.remaining_visible_in_project <= 1 {
        return (false, true);
    }
    (true, false)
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
    /// Mutates a single conversation's pin, lifecycle badge/tag, or archive state via `ConversationService`.
    pub fn mutate_cockpit_thread(
        &self,
        req: ThreadMutationRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "ConversationService is not paired yet".to_string())?;
        let cid = req.conversation_id.trim();
        if cid.is_empty() {
            return Err("conversation_id is required".to_string());
        }
        let conv = call_conversation_service(
            &ls_addr,
            &csrf,
            "GetConversation",
            &json!({ "conversationId": cid }),
            1200,
        )?;
        let pid = conv
            .pointer("/metadata/projectId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("outside-of-project");
        let overrides = self.load_cockpit_project_overrides()?;
        let (_, proj_icon, _, _, _) = Self::decorate_project_meta(pid, "", &overrides);
        let mut tags: Vec<String> = conv
            .pointer("/annotations/tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let raw_title = conv
            .pointer("/annotations/title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| conv.pointer("/state/summary").and_then(Value::as_str))
            .unwrap_or("Untitled Session");
        let (_, topic) = parse_title_parts(raw_title, &tags);
        let cur_pinned = conv
            .pointer("/annotations/pinned")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cur_starred = conv
            .pointer("/annotations/starred")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cur_archived = conv
            .pointer("/annotations/archived")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_keep = tags.iter().any(|t| t == "keep");

        let (ann, notice) = match req.action.trim() {
            "toggle_pin" => (
                json!({ "pinned": !cur_pinned }),
                if !cur_pinned {
                    format!("Pinned '{topic}' to top of sidebar")
                } else {
                    format!("Unpinned '{topic}'")
                },
            ),
            "archive" => (json!({ "archived": true }), format!("Archived '{topic}'")),
            "unarchive" => (
                json!({ "archived": false }),
                format!("Unarchived '{topic}' into Left Sidebar"),
            ),
            "close" => {
                tags.retain(|t| !t.starts_with("status:"));
                tags.push("status:closed".to_string());
                let new_title = format!("{proj_icon} {} {topic}", status_badge_for("DONE"));
                let is_active_proj = overrides
                    .get(pid)
                    .is_some_and(|ov| ov.lifecycle == "active");
                let vis_top = if is_active_proj && !cur_archived {
                    let summaries = load_summary_meta_map(&summaries_db_path());
                    list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), false, 1)
                        .unwrap_or_default()
                        .iter()
                        .filter(|c| !is_ls_child_conversation(c, Some(&summaries)))
                        .count()
                } else {
                    0
                };
                if cur_pinned || cur_starred || is_keep {
                    (
                        json!({ "title": new_title, "tags": tags, "archived": false }),
                        format!("Confirmed close on '{topic}' (kept visible: pinned/starred/keep)"),
                    )
                } else if !cur_archived && is_active_proj && vis_top <= 1 {
                    let (proj_name, _, _, _, _) = Self::decorate_project_meta(pid, "", &overrides);
                    if self.spawn_empty_qa_anchor(&ls_addr, &csrf, pid, &proj_name, &proj_icon).is_ok() {
                        (
                            json!({ "title": new_title, "tags": tags, "archived": true }),
                            format!("Closed & archived '{topic}' (spawned clean Q&A anchor for {proj_name})"),
                        )
                    } else {
                        (
                            json!({ "title": new_title, "tags": tags, "archived": false }),
                            format!("Confirmed close on '{topic}' (kept as Active 1-chat floor anchor until next chat opens)"),
                        )
                    }
                } else {
                    (
                        json!({ "title": new_title, "tags": tags, "archived": true }),
                        format!("Closed & archived '{topic}'"),
                    )
                }
            }
            mode @ ("done" | "hold" | "todo" | "info" | "work" | "plan" | "wait") => {
                let code = mode.to_ascii_uppercase();
                let prev_mode = infer_wait_from_mode(raw_title, &tags);
                tags.retain(|t| !t.starts_with("status:") && !t.starts_with("wait_from:"));
                tags.push(format!("status:{mode}"));
                if mode == "wait" {
                    tags.push(format!("wait_from:{prev_mode}"));
                }
                let new_title = format!("{proj_icon} {} {topic}", status_badge_for(&code));
                (
                    json!({ "title": new_title, "tags": tags, "archived": false }),
                    format!("Marked '{topic}' as {code}"),
                )
            }
            other => return Err(format!("Unsupported thread action '{other}'")),
        };

        call_conversation_service(
            &ls_addr,
            &csrf,
            "UpdateConversation",
            &json!({ "conversationId": cid, "annotations": ann }),
            1500,
        )?;
        self.emit("cockpit_updated", pid, cid);
        self.build_cockpit_snapshot(None, Some(notice))
    }

    /// Toggles a project `Active` (unarchiving its latest anchor chat if 0 visible) or `Park` (archiving idle unpinned/unstarred chats).
    pub fn set_cockpit_project_lifecycle(
        &self,
        req: ProjectLifecycleRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let pid = req.agy_project_id.trim();
        let next = req.lifecycle.trim();
        if pid.is_empty() || !matches!(next, "active" | "parked" | "unused" | "auto") {
            return Err("Valid agy_project_id and lifecycle (active|parked|unused|auto) required".to_string());
        }
        self.seed_cockpit_config(CockpitSeedRequest {
            projects: vec![CockpitProjectOverride {
                agy_project_id: pid.to_string(),
                lifecycle: next.to_string(),
                ..CockpitProjectOverride::default()
            }],
            ..Default::default()
        })?;

        let mut note = format!("Set project lifecycle to {next}");
        if let Some((ls_addr, csrf)) = self.resolve_ls_creds() {
            if next == "active" {
                let summaries = load_summary_meta_map(&summaries_db_path());
                let vis = list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), false, 1)
                    .unwrap_or_default();
                let top_vis = vis
                    .iter()
                    .filter(|c| !is_ls_child_conversation(c, Some(&summaries)))
                    .count();
                if top_vis == 0
                    && let Ok(all) = list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), true, 1)
                    && let Some(anchor) = all
                        .into_iter()
                        .find(|c| !is_ls_child_conversation(c, Some(&summaries)))
                    && let Some(cid) = anchor.get("id").and_then(Value::as_str)
                {
                    let _ = call_conversation_service(
                        &ls_addr,
                        &csrf,
                        "UpdateConversation",
                        &json!({ "conversationId": cid, "annotations": { "archived": false } }),
                        1500,
                    );
                    note = "Activated project & unarchived latest anchor chat into Left Sidebar".to_string();
                }
            } else if next == "parked"
                && let Ok(vis) = list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), false, 3)
            {
                let mut archived_n = 0usize;
                for c in vis {
                    let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
                    let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
                    let run_state = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE");
                    if pinned || starred || run_state == "RUN_STATE_RUNNING" {
                        continue;
                    }
                    if let Some(cid) = c.get("id").and_then(Value::as_str)
                        && call_conversation_service(
                            &ls_addr,
                            &csrf,
                            "UpdateConversation",
                            &json!({ "conversationId": cid, "annotations": { "archived": true } }),
                            1200,
                        )
                        .is_ok()
                    {
                        archived_n += 1;
                    }
                }
                note = format!("Parked project & archived {archived_n} resting chat(s) from Left Sidebar");
            }
        }

        self.emit("cockpit_updated", pid, next);
        self.build_cockpit_snapshot(None, Some(note))
    }

    /// Archives stale `> 5h` `DONE` conversations while enforcing a 1-chat unarchived floor on every `Active` project.
    pub fn sweep_stale_done_threads(&self) -> Result<CockpitFullSnapshot, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "ConversationService is not paired yet".to_string())?;
        let overrides = self.load_cockpit_project_overrides()?;
        let convs = list_ls_conversations_paged(&ls_addr, &csrf, None, false, 5)?;
        let summaries = load_summary_meta_map(&summaries_db_path());
        let now = now_ms();

        let mut visible_per_proj: HashMap<String, usize> = HashMap::new();
        for c in &convs {
            if is_ls_child_conversation(c, Some(&summaries)) {
                continue;
            }
            let pid = c
                .pointer("/metadata/projectId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("outside-of-project")
                .to_string();
            *visible_per_proj.entry(pid).or_insert(0) += 1;
        }

        let mut archived_count = 0usize;
        let mut floor_kept = 0usize;

        for c in &convs {
            if is_ls_child_conversation(c, Some(&summaries)) {
                continue;
            }
            let Some(cid) = c.get("id").and_then(Value::as_str) else {
                continue;
            };
            let pid = c
                .pointer("/metadata/projectId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("outside-of-project")
                .to_string();
            let tags: Vec<String> = c
                .pointer("/annotations/tags")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let raw_title = c.pointer("/annotations/title").and_then(Value::as_str).unwrap_or("");
            let (code, _) = parse_title_parts(raw_title, &tags);
            let is_closed = tags.iter().any(|t| t == "status:closed");
            let is_done = is_closed || code == "DONE" || tags.iter().any(|t| t == "status:done");
            let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
            let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
            let is_keep = code == "KEEP" || tags.iter().any(|t| t == "keep");
            let is_idle = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE") == "RUN_STATE_IDLE";
            let update_str = c.pointer("/state/updateTime").and_then(Value::as_str).unwrap_or("");
            let update_ms = parse_rfc3339_ms(update_str).unwrap_or(0);
            let update_ns = parse_rfc3339_ns(update_str);
            let sm = summaries.get(cid);
            let ls_raw_status = if is_idle { "CASCADE_RUN_STATUS_IDLE" } else { "CASCADE_RUN_STATUS_RUNNING" };
            let unread = self.resolve_live_unread(
                cid,
                sm.map(|m| m.raw_status.as_str()),
                sm.and_then(|m| m.last_modified_ns),
                ls_raw_status,
                update_ns,
            );
            let age_hours = if update_ms > 0 && now > update_ms {
                (now - update_ms) as f64 / 3_600_000.0
            } else {
                0.0
            };
            let is_active_proj = overrides
                .get(&pid)
                .map(|ov| ov.lifecycle == "active")
                .unwrap_or(false);
            let left = visible_per_proj.get(&pid).copied().unwrap_or(0);

            let (do_archive, hit_floor) = should_sweep_done_chat(SweepCandidate {
                is_done,
                is_closed,
                pinned,
                starred,
                is_keep,
                is_unread: unread.is_unread,
                is_idle,
                age_hours,
                is_active_project: is_active_proj,
                remaining_visible_in_project: left,
            });
            if hit_floor {
                floor_kept += 1;
                continue;
            }
            if !do_archive {
                continue;
            }

            if call_conversation_service(
                &ls_addr,
                &csrf,
                "UpdateConversation",
                &json!({ "conversationId": cid, "annotations": { "archived": true } }),
                1200,
            )
            .is_ok()
            {
                archived_count += 1;
                if let Some(cnt) = visible_per_proj.get_mut(&pid) {
                    *cnt = cnt.saturating_sub(1);
                }
            }
        }

        self.emit("cockpit_updated", "", "sweep_done");
        let msg = if floor_kept > 0 {
            format!("Archived {archived_count} stale >5h DONE chat(s) ({floor_kept} anchor chat protected for Active projects)")
        } else {
            format!("Archived {archived_count} stale >5h DONE chat(s)")
        };
        self.build_cockpit_snapshot(None, Some(msg))
    }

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
            .and_then(|m| m.get("close_triage_next_due_ms").and_then(|s| s.parse::<u64>().ok()))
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

            let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
            let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
            let is_running = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("") == "RUN_STATE_RUNNING";
            if pinned || starred || is_running {
                continue;
            }
            let tags: Vec<String> = c
                .pointer("/annotations/tags")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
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

            elig_by_proj.entry(pid.clone()).or_default().push(RadarThreadCard {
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
            // Sort oldest-first so if an Active project only has eligible chats, its newest chat stays as the 1-chat floor anchor.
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

    /// Idempotently mirrors the 4-hour Close-Triage prompt onto Monitor-2 HUD (`sys-close-triage` in `cockpit_asks`) when due, and dismisses it when empty or snoozed.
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
            let question = format!("Close & archive {n} idle DONE/CHAT thread(s) (untouched >= 1h)?");
            let option_a = format!("Close All {n} & Archive (1-chat floor safe)");
            let option_b = "Snooze 4 Hours (Keep open)".to_string();
            let recommendation = "Option A — bubbles finished/Q&A rows down so active WORK stays on top".to_string();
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
                .map(|c| format!("[{}] {} ({} {})", c.proj_name, c.topic, c.status_code, c.age_label))
                .collect();
            if n > 3 {
                ctx_parts.push(format!("+{} more", n - 3));
            }
            let context_line = ctx_parts.join(" • ");

            let was_open = existing
                .as_ref()
                .is_some_and(|(st, _, _, _, _)| matches!(st.as_str(), "parked" | "pending"));
            if was_open
                && existing.as_ref().is_some_and(|(_, proj, q, ctx, items_j)| {
                    proj == "System" && q == &question && ctx == &context_line && items_j == &triage_items_json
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
            let ev = if was_open { "cockpit_updated" } else { "ask_opened" };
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

    /// Executes 1-click batch close (`close_selected` / `close_all`) or `snooze` (4h default) from Zone-3 Radar or Monitor-2 HUD.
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
            .ok_or_else(|| "ConversationService is not paired yet".to_string())?;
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

        // Process oldest candidates first so Active projects always retain their newest remaining chat as the 1-chat floor anchor.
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
        let mut floor_kept = 0usize;

        for (_, cid) in ordered_ids {
            let Some(c) = conv_by_id.get(&cid) else {
                continue;
            };
            let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
            let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
            let is_running = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("") == "RUN_STATE_RUNNING";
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
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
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

        let next_due = now + CLOSE_TRIAGE_INTERVAL_MS;
        if let Ok(conn) = self.open_local_conn() {
            let _ = Self::set_cockpit_pref(&conn, "close_triage_next_due_ms", &next_due.to_string());
            let _ = conn.execute(
                "UPDATE cockpit_asks SET status = 'answered', choice = 'a', resolved_at_ms = ?2 WHERE ask_id = ?1",
                params![SYS_CLOSE_TRIAGE_ASK_ID, now as i64],
            );
        }
        self.emit("ask_resolved", "System", SYS_CLOSE_TRIAGE_ASK_ID);
        let msg = if floor_kept > 0 {
            format!("Closed & archived {closed_count} thread(s) ({floor_kept} kept as 1-chat project anchor; next check in 4h)")
        } else {
            format!("Closed & archived {closed_count} idle thread(s) (next check in 4h)")
        };
        self.build_cockpit_snapshot(None, Some(msg))
    }

    /// Lightweight zero-LLM periodic hygiene tick: runs only when opted in (`auto_archive_done` / `close_triage_enabled`).
    pub fn background_hygiene_tick(&self) {
        let focus = match self.get_cockpit_focus_state() {
            Ok(f) => f,
            Err(_) => return,
        };
        if !focus.auto_archive_done && !focus.close_triage_enabled {
            return;
        }
        let Some((ls_addr, csrf)) = self.resolve_ls_creds() else {
            return;
        };
        if let Ok(mut convs) = list_ls_conversations_paged(&ls_addr, &csrf, None, false, 4) {
            let overrides = self.load_cockpit_project_overrides().unwrap_or_default();
            let summaries = load_summary_meta_map(&summaries_db_path());
            let now = now_ms();

            let mut archived_ids: HashSet<String> = HashSet::new();
            if focus.auto_archive_done {
                // Auto-archive overflow `status:closed` anchors and `> 5h` untouched `DONE` chats (oldest-first so Active 1-chat floor keeps the newest).
                let mut vis_per_proj: HashMap<String, usize> = HashMap::new();
                for c in &convs {
                    if is_ls_child_conversation(c, Some(&summaries)) {
                        continue;
                    }
                    let pid = c
                        .pointer("/metadata/projectId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("outside-of-project")
                        .to_string();
                    *vis_per_proj.entry(pid).or_insert(0) += 1;
                }
                let mut order: Vec<usize> = (0..convs.len()).collect();
                order.sort_by_key(|&i| {
                    convs[i]
                        .pointer("/state/updateTime")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339_ms)
                        .unwrap_or(0)
                });
                for idx in order {
                    let c = &convs[idx];
                    if is_ls_child_conversation(c, Some(&summaries)) {
                        continue;
                    }
                    let tags: Vec<String> = c
                        .pointer("/annotations/tags")
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                        .unwrap_or_default();
                    let raw_title = c
                        .pointer("/annotations/title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| c.pointer("/state/summary").and_then(Value::as_str))
                        .unwrap_or("");
                    let (code, _) = parse_title_parts(raw_title, &tags);
                    let is_closed = tags.iter().any(|t| t == "status:closed");
                    let is_done = is_closed || code == "DONE" || tags.iter().any(|t| t == "status:done");
                    if !is_done {
                        continue;
                    }
                    let pid = c
                        .pointer("/metadata/projectId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("outside-of-project")
                        .to_string();
                    let is_active = overrides.get(&pid).is_some_and(|ov| ov.lifecycle == "active");
                    let left = vis_per_proj.get(&pid).copied().unwrap_or(0);
                    let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
                    let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
                    let is_idle = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE") == "RUN_STATE_IDLE";
                    let update_str = c.pointer("/state/updateTime").and_then(Value::as_str).unwrap_or("");
                    let update_ms = parse_rfc3339_ms(update_str).unwrap_or(0);
                    let update_ns = parse_rfc3339_ns(update_str);
                    let cid_opt = c.get("id").and_then(Value::as_str);
                    let sm = cid_opt.and_then(|id| summaries.get(id));
                    let ls_raw_status = if is_idle { "CASCADE_RUN_STATUS_IDLE" } else { "CASCADE_RUN_STATUS_RUNNING" };
                    let is_unread = cid_opt.is_some_and(|id| {
                        self.resolve_live_unread(
                            id,
                            sm.map(|m| m.raw_status.as_str()),
                            sm.and_then(|m| m.last_modified_ns),
                            ls_raw_status,
                            update_ns,
                        )
                        .is_unread
                    });
                    let age_hours = if update_ms > 0 && now > update_ms { (now - update_ms) as f64 / 3_600_000.0 } else { 0.0 };
                    let (do_arc, _) = should_sweep_done_chat(SweepCandidate {
                        is_done,
                        is_closed,
                        pinned,
                        starred,
                        is_keep: code == "KEEP" || tags.iter().any(|t| t == "keep"),
                        is_unread,
                        is_idle,
                        age_hours,
                        is_active_project: is_active,
                        remaining_visible_in_project: left,
                    });
                    if do_arc
                        && let Some(cid) = c.get("id").and_then(Value::as_str)
                        && call_conversation_service(
                            &ls_addr,
                            &csrf,
                            "UpdateConversation",
                            &json!({ "conversationId": cid, "annotations": { "archived": true } }),
                            1200,
                        )
                        .is_ok()
                    {
                        archived_ids.insert(cid.to_string());
                        if let Some(cnt) = vis_per_proj.get_mut(&pid) {
                            *cnt = cnt.saturating_sub(1);
                        }
                    }
                }
                if !archived_ids.is_empty() {
                    convs.retain(|c| c.get("id").and_then(Value::as_str).is_none_or(|id| !archived_ids.contains(id)));
                    self.emit("cockpit_updated", "", "hygiene_tick");
                }
            }

            if focus.close_triage_enabled {
                let disk_map = crate::agy_radar_parse::discover_disk_projects()
                    .into_iter()
                    .map(|(id, name, ws, sc)| (id, (name, ws, sc)))
                    .collect();
                let triage = self.compute_close_triage_state(&convs, &overrides, &disk_map, now);
                let _ = self.sync_close_triage_hud_card(&triage);
            }
        }
    }

    pub fn mutate_cockpit_todos_and_emit(
        &self,
        req: TodosMutateRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let fast_before = self.build_fast_todos_snapshot(None)?;
        let project_metas = self.collect_project_spine_metas(&fast_before.projects);
        let todos_path = (!fast_before.focus.todos_path.trim().is_empty())
            .then(|| PathBuf::from(&fast_before.focus.todos_path));
        let is_read_only = matches!(req.op.trim(), "" | "read" | "list");
        let updated_todos = mutate_todos_with_cap(
            todos_path.as_deref(),
            &project_metas,
            &req,
            fast_before.focus.todo_cap,
        )?;
        let note = updated_todos.notice.clone();
        if !is_read_only {
            self.emit("cockpit_updated", "", "todos");
        }
        let mut next = fast_before;
        next.todos = updated_todos;
        next.notice = note;
        Ok(next)
    }

    fn record_recent_rename(&self, conversation_id: &str, prev_title: &str, new_title: &str) {
        let path = self.recent_renames_path();
        let now = now_ms();
        let mut map: serde_json::Map<String, Value> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.retain(|_, v| {
            let ts = v.get("renamed_at_ms").and_then(Value::as_u64).unwrap_or(0);
            ts > 0 && now.saturating_sub(ts) <= 900_000
        });
        map.insert(
            conversation_id.to_string(),
            json!({
                "prev_title": prev_title,
                "new_title": new_title,
                "renamed_at_ms": now,
            }),
        );
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(map)) {
            let _ = std::fs::write(&path, text.as_bytes());
        }
    }

    /// Sets deterministic `<ProjColor> [📌 ]<Badge> <Topic>` title + `status:*` tags + optional `keep`,
    /// records `recent-renames.json` for HUD `RENAMED` cue, and protects the Active-project 1-chat floor.
    pub fn set_chat_lifecycle_title(&self, req: SetChatStatusRequest) -> Result<Value, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "ConversationService is not paired yet".to_string())?;
        let cid = req.conversation_id.trim();
        if cid.is_empty() {
            return Err("conversation_id is required".to_string());
        }
        let status_norm = req.status.trim().to_ascii_lowercase();
        let badge_code = match status_norm.as_str() {
            "work" => "WORK",
            "plan" => "PLAN",
            "wait" => "WAIT",
            "chat" => "CHAT",
            "todo" => "TODO",
            "hold" => "HOLD",
            "info" => "INFO",
            "done" => "DONE",
            "closed" => "DONE",
            other => {
                return Err(format!(
                    "Invalid status '{other}' (expected work|plan|wait|chat|todo|hold|info|done|closed)"
                ));
            }
        };

        let conv = call_conversation_service(
            &ls_addr,
            &csrf,
            "GetConversation",
            &json!({ "conversationId": cid }),
            1500,
        )?;
        let pid = conv
            .pointer("/metadata/projectId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("outside-of-project");
        let overrides = self.load_cockpit_project_overrides()?;
        let (proj_name, proj_icon, _, _, _) = Self::decorate_project_meta(pid, "", &overrides);
        let mut tags: Vec<String> = conv
            .pointer("/annotations/tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let old_title = conv
            .pointer("/annotations/title")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| conv.pointer("/state/summary").and_then(Value::as_str))
            .unwrap_or("Untitled Session")
            .to_string();
        let (_, existing_topic) = parse_title_parts(&old_title, &tags);
        let raw_topic = if req.topic.trim().is_empty() {
            existing_topic
        } else {
            req.topic.trim().to_string()
        };
        let topic: String = raw_topic.chars().take(28).collect();
        let topic = if topic.trim().is_empty() {
            "Session".to_string()
        } else {
            topic.trim().to_string()
        };

        let prev_mode = infer_wait_from_mode(&old_title, &tags);
        let had_keep = tags.iter().any(|t| t == "keep");
        let is_keep = req.keep.unwrap_or(had_keep);
        tags.retain(|t| !t.starts_with("status:") && !t.starts_with("wait_from:") && t != "keep");
        tags.push(format!("status:{status_norm}"));
        if status_norm == "wait" {
            tags.push(format!("wait_from:{prev_mode}"));
        }
        if is_keep {
            tags.push("keep".to_string());
        }

        let keep_prefix = if is_keep { "📌 " } else { "" };
        let new_title = format!("{proj_icon} {keep_prefix}{} {topic}", status_badge_for(badge_code));

        let cur_pinned = conv
            .pointer("/annotations/pinned")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cur_starred = conv
            .pointer("/annotations/starred")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cur_archived = conv
            .pointer("/annotations/archived")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut archive = false;
        if status_norm == "closed" && !req.no_archive && !cur_pinned && !cur_starred && !is_keep {
            let is_active_proj = overrides
                .get(pid)
                .is_some_and(|ov| ov.lifecycle == "active");
            let vis_top = if is_active_proj && !cur_archived {
                let summaries = load_summary_meta_map(&summaries_db_path());
                list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), false, 1)
                    .unwrap_or_default()
                    .iter()
                    .filter(|c| !is_ls_child_conversation(c, Some(&summaries)))
                    .count()
            } else {
                0
            };
            if is_active_proj && vis_top <= 1 {
                if self
                    .spawn_empty_qa_anchor(&ls_addr, &csrf, pid, &proj_name, &proj_icon)
                    .is_ok()
                {
                    archive = true;
                }
            } else {
                archive = true;
            }
        }

        let ann = if status_norm == "closed" {
            json!({ "title": new_title, "tags": tags, "archived": archive })
        } else {
            json!({ "title": new_title, "tags": tags, "archived": false })
        };
        call_conversation_service(
            &ls_addr,
            &csrf,
            "UpdateConversation",
            &json!({ "conversationId": cid, "annotations": ann }),
            1500,
        )?;
        let renamed = crate::agy_radar_parse::topic_changed(&old_title, &new_title);
        if renamed {
            self.record_recent_rename(cid, &old_title, &new_title);
        }
        self.emit("cockpit_updated", pid, cid);
        Ok(json!({
            "ok": true,
            "conversation_id": cid,
            "prev_title": old_title,
            "title": new_title,
            "status": status_norm,
            "keep": is_keep,
            "archived": archive,
            "renamed": renamed,
        }))
    }

    /// Auto-restores a `status:wait` / `[WAIT]` conversation back to its prior `wait_from:<mode>`
    /// (defaulting to `"plan"`) when the user sends a new reply (`PreInvocation` / `PostToolUse`).
    pub fn clear_wait_status_if_present(&self, conversation_id: &str) -> Result<bool, String> {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return Ok(false);
        }
        let ann = self
            .annotations
            .get_for_id(&crate::agy_annotations::annotations_dir_path(), cid);
        if ann.file_exists && !ann.is_wait_tagged {
            return Ok(false);
        }
        let Some((ls_addr, csrf)) = self.resolve_ls_creds() else {
            return Ok(false);
        };
        let conv = call_conversation_service(
            &ls_addr,
            &csrf,
            "GetConversation",
            &json!({ "conversationId": cid }),
            1200,
        )?;
        let tags: Vec<String> = conv
            .pointer("/annotations/tags")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let raw_title = conv
            .pointer("/annotations/title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_waiting = tags.iter().any(|t| t == "status:wait") || raw_title.contains("[WAIT]");
        if !is_waiting {
            return Ok(false);
        }
        let restore_mode = if tags.iter().any(|t| t == "wait_from:work") {
            "work"
        } else if tags.iter().any(|t| t == "wait_from:chat") {
            "chat"
        } else {
            "plan"
        };
        let _ = self.set_chat_lifecycle_title(SetChatStatusRequest {
            conversation_id: cid.to_string(),
            status: restore_mode.to_string(),
            topic: String::new(),
            keep: None,
            no_archive: false,
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_radar_parse::{decode_file_uri, parse_rfc3339_ms, status_badge_for};

    #[test]
    fn active_projects_preserve_one_chat_floor_while_parked_projects_sweep_to_zero() {
        // Active project with 2 stale DONE chats -> archives first, protects last 1!
        let mk = |pinned, is_closed, is_unread, age, active, rem| SweepCandidate {
            is_done: true,
            is_closed,
            pinned,
            starred: false,
            is_keep: false,
            is_unread,
            is_idle: true,
            age_hours: age,
            is_active_project: active,
            remaining_visible_in_project: rem,
        };
        assert_eq!(should_sweep_done_chat(mk(false, false, false, 6.0, true, 2)), (true, false));
        assert_eq!(should_sweep_done_chat(mk(false, false, false, 6.0, true, 1)), (false, true));
        assert_eq!(should_sweep_done_chat(mk(false, false, false, 6.0, false, 1)), (true, false));
        assert_eq!(should_sweep_done_chat(mk(true, false, false, 48.0, false, 3)), (false, false));
        assert_eq!(should_sweep_done_chat(mk(false, false, false, 3.0, false, 3)), (false, false));
        // Unread safety guard: never auto-archive a conversation while `is_unread == true`.
        assert_eq!(should_sweep_done_chat(mk(false, false, true, 12.0, false, 5)), (false, false));
        assert_eq!(should_sweep_done_chat(mk(false, true, true, 2.0, false, 5)), (false, false));
        // Stage-2 Confirmed Close (`status:closed`) sweeps immediately at 0h unless hitting Active 1-chat floor!
        assert_eq!(should_sweep_done_chat(mk(false, true, false, 0.05, true, 2)), (true, false));
        assert_eq!(should_sweep_done_chat(mk(false, true, false, 0.05, true, 1)), (false, true));
        assert_eq!(should_sweep_done_chat(mk(false, true, false, 0.05, false, 1)), (true, false));
        // 4h Close-Triage candidate floor math
        assert_eq!(max_closable_in_project(3, 2, true), 2);
        assert_eq!(max_closable_in_project(2, 2, true), 1);
        assert_eq!(max_closable_in_project(1, 1, true), 0);
        assert_eq!(max_closable_in_project(1, 1, false), 1);
        // Monochrome checkmark invariant (never neon green \u{2705})
        assert_eq!(status_badge_for("DONE"), "✓[DONE]");
        assert!(!status_badge_for("DONE").contains('\u{2705}'));
        assert_eq!(decode_file_uri("file:///f%3A/Projects/DemoApp"), "F:/Projects/DemoApp");
        assert!(parse_rfc3339_ms("2026-12-19T18:03:23-03:00").unwrap() > 1_700_000_000_000);
    }
}
