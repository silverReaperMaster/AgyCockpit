//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_hygiene_sweep.rs
//!
//! 1. RESPONSIBILITY:
//!    - Automated `> 5h DONE` and Stage-2 `status:closed` auto-sink sweeper plus the zero-LLM 5-minute background hygiene tick.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `AUTO_SINK_DONE_HOURS`, `SweepCandidate`, `should_sweep_done_chat`, `sweep_stale_done_threads`, and `background_hygiene_tick`.
//!    - Excludes: Interactive single-thread/project mutations (`agy_hygiene.rs`) and 4-hour Close-Triage candidate selection/execution (`agy_hygiene_triage.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Never auto-archive a conversation that is `is_unread == true`, `pinned`, `starred`, `keep`, or actively `RUN_STATE_RUNNING`.
//!    - Enforce the `1-chat floor` on `Active` projects (sorting background candidates oldest-first so the newest remaining conversation stays visible).
//! 4. DATA & MUTABILITY:
//!    - Evaluates live unread state via `CockpitStore::resolve_live_unread`, archives eligible conversations via loopback `ConversationService`, and triggers `sync_close_triage_hud_card` when opted in.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `active_projects_preserve_one_chat_floor_while_parked_projects_sweep_to_zero` unit tests.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::agy_catalog::CockpitFullSnapshot;
use crate::agy_cockpit::now_ms;
use crate::agy_radar_parse::{
    list_ls_conversations_paged, parse_rfc3339_ms, parse_rfc3339_ns, parse_title_parts,
    summaries_db_path,
};
use crate::agy_token_burn::{is_ls_child_conversation, load_summary_meta_map};
use crate::antigravity_rpc::call_conversation_service;
use crate::store::CockpitStore;

pub const AUTO_SINK_DONE_HOURS: f64 = 5.0;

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
    let eligible_by_state =
        cand.is_closed || (cand.is_done && cand.age_hours > AUTO_SINK_DONE_HOURS);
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

impl CockpitStore {
    /// Archives stale `> 5h` `DONE` conversations while enforcing a 1-chat unarchived floor on every `Active` project.
    pub fn sweep_stale_done_threads(&self) -> Result<CockpitFullSnapshot, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "Local ConversationService session is not connected yet".to_string())?;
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
                .unwrap_or("");
            let (code, _) = parse_title_parts(raw_title, &tags);
            let is_closed = tags.iter().any(|t| t == "status:closed");
            let is_done = is_closed || code == "DONE" || tags.iter().any(|t| t == "status:done");
            let pinned = c
                .pointer("/annotations/pinned")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let starred = c
                .pointer("/annotations/starred")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_keep = code == "KEEP" || tags.iter().any(|t| t == "keep");
            let is_idle = c
                .pointer("/state/runState")
                .and_then(Value::as_str)
                .unwrap_or("RUN_STATE_IDLE")
                == "RUN_STATE_IDLE";
            let update_str = c
                .pointer("/state/updateTime")
                .and_then(Value::as_str)
                .unwrap_or("");
            let update_ms = parse_rfc3339_ms(update_str).unwrap_or(0);
            let update_ns = parse_rfc3339_ns(update_str);
            let sm = summaries.get(cid);
            let ls_raw_status = if is_idle {
                "CASCADE_RUN_STATUS_IDLE"
            } else {
                "CASCADE_RUN_STATUS_RUNNING"
            };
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
            format!(
                "Archived {archived_count} stale >5h DONE chat(s) ({floor_kept} anchor chat protected for Active projects)"
            )
        } else {
            format!("Archived {archived_count} stale >5h DONE chat(s)")
        };
        self.build_cockpit_snapshot(None, Some(msg))
    }

    /// Lightweight zero-LLM periodic hygiene tick: runs only when opted in (`auto_archive_done` / `close_triage_enabled`).
    pub fn background_hygiene_tick(&self) {
        let Ok(focus) = self.get_cockpit_focus_state() else {
            return;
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
                        .unwrap_or("");
                    let (code, _) = parse_title_parts(raw_title, &tags);
                    let is_closed = tags.iter().any(|t| t == "status:closed");
                    let is_done =
                        is_closed || code == "DONE" || tags.iter().any(|t| t == "status:done");
                    if !is_done {
                        continue;
                    }
                    let pid = c
                        .pointer("/metadata/projectId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("outside-of-project")
                        .to_string();
                    let is_active = overrides
                        .get(&pid)
                        .is_some_and(|ov| ov.lifecycle == "active");
                    let left = vis_per_proj.get(&pid).copied().unwrap_or(0);
                    let pinned = c
                        .pointer("/annotations/pinned")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let starred = c
                        .pointer("/annotations/starred")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let is_idle = c
                        .pointer("/state/runState")
                        .and_then(Value::as_str)
                        .unwrap_or("RUN_STATE_IDLE")
                        == "RUN_STATE_IDLE";
                    let update_str = c
                        .pointer("/state/updateTime")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let update_ms = parse_rfc3339_ms(update_str).unwrap_or(0);
                    let update_ns = parse_rfc3339_ns(update_str);
                    let cid_opt = c.get("id").and_then(Value::as_str);
                    let sm = cid_opt.and_then(|id| summaries.get(id));
                    let ls_raw_status = if is_idle {
                        "CASCADE_RUN_STATUS_IDLE"
                    } else {
                        "CASCADE_RUN_STATUS_RUNNING"
                    };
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
                    let age_hours = if update_ms > 0 && now > update_ms {
                        (now - update_ms) as f64 / 3_600_000.0
                    } else {
                        0.0
                    };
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
                    convs.retain(|c| {
                        c.get("id")
                            .and_then(Value::as_str)
                            .is_none_or(|id| !archived_ids.contains(id))
                    });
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_radar_parse::{decode_file_uri, parse_rfc3339_ms, status_badge_for};

    #[test]
    fn active_projects_preserve_one_chat_floor_while_parked_projects_sweep_to_zero() {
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
        assert_eq!(
            should_sweep_done_chat(mk(false, false, false, 6.0, true, 2)),
            (true, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, false, false, 6.0, true, 1)),
            (false, true)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, false, false, 6.0, false, 1)),
            (true, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(true, false, false, 48.0, false, 3)),
            (false, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, false, false, 3.0, false, 3)),
            (false, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, false, true, 12.0, false, 5)),
            (false, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, true, true, 2.0, false, 5)),
            (false, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, true, false, 0.05, true, 2)),
            (true, false)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, true, false, 0.05, true, 1)),
            (false, true)
        );
        assert_eq!(
            should_sweep_done_chat(mk(false, true, false, 0.05, false, 1)),
            (true, false)
        );
        assert_eq!(status_badge_for("DONE"), "✓[DONE]");
        assert!(!status_badge_for("DONE").contains('\u{2705}'));
        assert_eq!(
            decode_file_uri("file:///f%3A/Projects/DemoApp"),
            "F:/Projects/DemoApp"
        );
        assert!(parse_rfc3339_ms("2026-12-19T18:03:23-03:00").unwrap() > 1_700_000_000_000);
    }
}
