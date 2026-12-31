//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_hygiene.rs
//!
//! 1. RESPONSIBILITY:
//!    - Interactive Left-Sidebar thread & project lifecycle mutations: 1-click thread pin/hold/done/close/wait, Active/Park project toggling, `TODOS.md` mutation emission, deterministic `<ProjColor> <Badge> <Topic>` title updates, and automatic `❓[WAIT]` restoration on user reply.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `SetChatStatusRequest`, `ThreadMutationRequest`, `ProjectLifecycleRequest`, `mutate_cockpit_thread`, `set_cockpit_project_lifecycle`, `mutate_cockpit_todos_and_emit`, `set_chat_lifecycle_title`, and `clear_wait_status_if_present`.
//!    - Excludes: Automated `> 5h DONE` sweeping and 4-hour Close-Triage batch actions (`agy_hygiene_triage.rs`, re-exported here).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Preserve the `1-chat floor` on `Active` projects when closing the sole visible top-level conversation by spawning a clean Q&A anchor first.
//!    - Record `recent-renames.json` (`15 min` prune window) only when the normalized topic genuinely changed.
//! 4. DATA & MUTABILITY:
//!    - Reads RAM-only LS pairing credentials from `CockpitStore`, mutates Antigravity conversation annotations over loopback `ConversationService`, and atomically writes `recent-renames.json`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and monochrome `✓[DONE]` / wait-from restoration unit tests.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agy_catalog::CockpitFullSnapshot;
use crate::agy_cockpit::{CockpitProjectOverride, CockpitSeedRequest, now_ms};
use crate::agy_radar_parse::{
    list_ls_conversations_paged, parse_title_parts, status_badge_for, summaries_db_path,
};
use crate::agy_todos::{TodosMutateRequest, mutate_todos_with_cap};
use crate::agy_token_burn::{is_ls_child_conversation, load_summary_meta_map};
use crate::antigravity_rpc::call_conversation_service;
use crate::store::CockpitStore;

pub use crate::agy_hygiene_sweep::AUTO_SINK_DONE_HOURS;
pub use crate::agy_hygiene_triage::{
    CLOSE_TRIAGE_IDLE_HOURS, CloseTriageActionRequest, CloseTriageState, SYS_CLOSE_TRIAGE_ASK_ID,
};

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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectLifecycleRequest {
    pub agy_project_id: String,
    /// `"active" | "parked" | "unused" | "auto"`
    pub lifecycle: String,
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

impl CockpitStore {
    /// Mutates a single conversation's pin, lifecycle badge/tag, or archive state via `ConversationService`.
    pub fn mutate_cockpit_thread(
        &self,
        req: ThreadMutationRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "Local ConversationService session is not connected yet".to_string())?;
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
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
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
                    if self
                        .spawn_empty_qa_anchor(&ls_addr, &csrf, pid, &proj_name, &proj_icon)
                        .is_ok()
                    {
                        (
                            json!({ "title": new_title, "tags": tags, "archived": true }),
                            format!(
                                "Closed & archived '{topic}' (spawned clean Q&A anchor for {proj_name})"
                            ),
                        )
                    } else {
                        (
                            json!({ "title": new_title, "tags": tags, "archived": false }),
                            format!(
                                "Confirmed close on '{topic}' (kept as Active 1-chat floor anchor until next chat opens)"
                            ),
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

    /// Toggles a project `Active` (unarchiving its latest anchor chat if `0` visible) or `Park` (archiving idle unpinned/unstarred chats).
    pub fn set_cockpit_project_lifecycle(
        &self,
        req: ProjectLifecycleRequest,
    ) -> Result<CockpitFullSnapshot, String> {
        let pid = req.agy_project_id.trim();
        let next = req.lifecycle.trim();
        if pid.is_empty() || !matches!(next, "active" | "parked" | "unused" | "auto") {
            return Err(
                "Valid agy_project_id and lifecycle (active|parked|unused|auto) required"
                    .to_string(),
            );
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
                    && let Ok(all) =
                        list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), true, 1)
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
                    note = "Activated project & unarchived latest anchor chat into Left Sidebar"
                        .to_string();
                }
            } else if next == "parked"
                && let Ok(vis) = list_ls_conversations_paged(&ls_addr, &csrf, Some(pid), false, 3)
            {
                let mut archived_n = 0usize;
                for c in vis {
                    let pinned = c
                        .pointer("/annotations/pinned")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let starred = c
                        .pointer("/annotations/starred")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let run_state = c
                        .pointer("/state/runState")
                        .and_then(Value::as_str)
                        .unwrap_or("RUN_STATE_IDLE");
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
                note = format!(
                    "Parked project & archived {archived_n} resting chat(s) from Left Sidebar"
                );
            }
        }

        self.emit("cockpit_updated", pid, next);
        self.build_cockpit_snapshot(None, Some(note))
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
            .ok_or_else(|| "Local ConversationService session is not connected yet".to_string())?;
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
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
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
        let new_title = format!(
            "{proj_icon} {keep_prefix}{} {topic}",
            status_badge_for(badge_code)
        );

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
    /// (defaulting to `"plan"`) when the user sends a new reply (`PreInvocation`).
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
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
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
    use super::infer_wait_from_mode;

    #[test]
    fn infer_wait_from_mode_honors_explicit_tag_or_title_badge() {
        assert_eq!(
            infer_wait_from_mode("🔵 ⚡[WORK] Server Split", &[]),
            "work"
        );
        assert_eq!(
            infer_wait_from_mode("🔵 📐[PLAN] Server Split", &[]),
            "plan"
        );
        assert_eq!(
            infer_wait_from_mode(
                "🔵 ❓[WAIT] Server Split",
                &["wait_from:work".to_string()]
            ),
            "work"
        );
    }
}
