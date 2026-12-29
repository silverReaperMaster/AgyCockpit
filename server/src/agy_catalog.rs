//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_catalog.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Cross-project Antigravity catalog assembler and read-only `conversation_summaries.db` `< 15 ms` FTS5 search engine.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::collections::{HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agy_cockpit::{AskArchitectCard, CockpitFocusState, CockpitProjectOverride, now_ms};
use crate::agy_hygiene::CloseTriageState;
use crate::agy_radar_parse::{
    discover_disk_projects, format_age_label, list_ls_conversations_paged, parse_rfc3339_ms,
    parse_title_parts, read_transcript_tail_signal, status_badge_for, summaries_db_path,
};
use crate::agy_todos::{
    ActiveSidetrackSource, CockpitTodosSnapshot, load_todos_snapshot_with_cap,
};
use crate::agy_token_burn::{TokenBurnSnapshot, is_ls_child_conversation, load_summary_meta_map};
use crate::store::CockpitStore;

/// Single project card across all `~/.gemini/config/projects/*.json` workspaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogProjectCard {
    pub agy_project_id: String,
    pub name: String,
    pub color_icon: String,
    pub spine_hex: String,
    pub workspace_path: String,
    pub is_sidecar: bool,
    pub lifecycle: String,
    pub explicit_lifecycle: String,
    pub visible_chats: usize,
    pub total_chats: usize,
    pub running_chats: usize,
    pub waiting_chats: usize,
    pub latest_conversation_id: String,
    pub latest_title: String,
    pub last_modified: String,
    pub has_sidetracks: bool,
}

/// Conversation triage card rendered in Tab 1 (Radar & Asks).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadarThreadCard {
    pub id: String,
    pub project_id: String,
    pub proj_name: String,
    pub proj_icon: String,
    pub spine_hex: String,
    pub status_code: String,
    pub status_badge: String,
    pub topic: String,
    pub full_title: String,
    pub preview: String,
    pub ask_type: String,
    pub age_label: String,
    pub pinned: bool,
    pub starred: bool,
    pub archived: bool,
    pub running: bool,
    pub has_error_tail: bool,
    pub update_time_ms: u64,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(default)]
    pub marked_as_unread: bool,
    #[serde(default)]
    pub last_user_view_time_ms: Option<i64>,
}

/// Search hit from `conversation_summaries.db` (`< 15 ms` FTS5 / title lookup).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchChatHit {
    pub conversation_id: String,
    pub project_id: String,
    pub proj_name: String,
    pub proj_icon: String,
    pub spine_hex: String,
    pub title: String,
    pub preview: String,
    pub step_count: i64,
    pub archived: bool,
    pub last_modified: String,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(default)]
    pub marked_as_unread: bool,
    #[serde(default)]
    pub last_user_view_time_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitSearchResponse {
    pub query: String,
    pub elapsed_us: u64,
    pub matched_projects: Vec<CatalogProjectCard>,
    pub matched_chats: Vec<SearchChatHit>,
}

/// Unified MCP App (`Projects`, `Todos`, `Attention Radar`) & Monitor-2 HUD snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CockpitFullSnapshot {
    pub ok: bool,
    #[serde(default)]
    pub fast_todos_only: bool,
    pub ls_paired: bool,
    pub ls_reachable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ls_error: Option<String>,
    pub focus: CockpitFocusState,
    pub asks: Vec<AskArchitectCard>,
    pub waiting: Vec<RadarThreadCard>,
    pub running: Vec<RadarThreadCard>,
    pub parked_threads: Vec<RadarThreadCard>,
    pub close_triage: CloseTriageState,
    pub done_visible_count: usize,
    pub stale_done_count: usize,
    pub todos: CockpitTodosSnapshot,
    pub projects: Vec<CatalogProjectCard>,
    pub active_projects_count: usize,
    pub parked_projects_count: usize,
    pub unused_projects_count: usize,
    pub total_chats_indexed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_burn: Option<TokenBurnSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<CockpitSearchResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct SummaryAgg {
    total_chats: usize,
    latest_id: String,
    latest_title: String,
    last_modified: String,
}

fn load_summaries_agg() -> (HashMap<String, SummaryAgg>, usize) {
    let Ok(conn) = Connection::open_with_flags(
        summaries_db_path(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return (HashMap::new(), 0);
    };
    let _ = conn.busy_timeout(Duration::from_millis(1200));
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, last_modified_time, project_id
         FROM conversation_summaries
         WHERE COALESCE(parent_conversation_id, '') = '' AND COALESCE(nesting_depth, 0) = 0 AND COALESCE(agent_name, '') = ''
         ORDER BY last_modified_time DESC",
    ) else {
        return (HashMap::new(), 0);
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    }) else {
        return (HashMap::new(), 0);
    };

    let mut map: HashMap<String, SummaryAgg> = HashMap::new();
    let mut total = 0usize;
    for (cid, title, lmt, raw_pid) in rows.flatten() {
        let pid = if raw_pid.trim().is_empty() {
            "outside-of-project".to_string()
        } else {
            raw_pid
        };
        total += 1;
        let entry = map.entry(pid).or_default();
        entry.total_chats += 1;
        if entry.latest_id.is_empty() {
            entry.latest_id = cid;
            entry.latest_title = title;
            entry.last_modified = lmt;
        }
    }
    (map, total)
}

impl CockpitStore {
    pub(crate) fn resolve_ls_creds(&self) -> Option<(String, String)> {
        if let Ok(Some((addr, tok))) = self.load_latest_ls_credentials()
            && !addr.is_empty()
            && !tok.is_empty()
        {
            return Some((addr, tok));
        }
        let addr = env::var("ANTIGRAVITY_LS_ADDRESS").ok()?;
        let tok = env::var("ANTIGRAVITY_CSRF_TOKEN").unwrap_or_default();
        if addr.trim().is_empty() || tok.trim().is_empty() {
            None
        } else {
            Some((addr, tok))
        }
    }

    pub(crate) fn decorate_project_meta(
        pid: &str,
        disk_name: &str,
        overrides: &HashMap<String, CockpitProjectOverride>,
    ) -> (String, String, String, String, String) {
        let (def_label, def_icon, def_hex) =
            crate::antigravity_bridge::resolve_default_project_spine(pid);
        if let Some(ov) = overrides.get(pid) {
            let name = if !ov.display_name.is_empty() {
                ov.display_name.clone()
            } else if !disk_name.is_empty() {
                disk_name.to_string()
            } else if !def_label.is_empty() {
                def_label.to_string()
            } else {
                pid.to_string()
            };
            let icon = if ov.color_icon.is_empty() {
                def_icon.to_string()
            } else {
                ov.color_icon.clone()
            };
            let hex = if ov.spine_hex.is_empty() {
                def_hex.to_string()
            } else {
                ov.spine_hex.clone()
            };
            let explicit = if ov.lifecycle.is_empty() { "auto".to_string() } else { ov.lifecycle.clone() };
            return (name, icon, hex, explicit, ov.workspace_path.clone());
        }
        let name = if !def_label.is_empty() {
            def_label.to_string()
        } else if !disk_name.is_empty() {
            disk_name.to_string()
        } else {
            pid.to_string()
        };
        (
            name,
            def_icon.to_string(),
            def_hex.to_string(),
            "auto".to_string(),
            String::new(),
        )
    }

    pub(crate) fn collect_active_sidetrack_sources(
        &self,
        projects: &[CatalogProjectCard],
    ) -> Vec<ActiveSidetrackSource> {
        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        for p in projects {
            if p.lifecycle != "active" || p.workspace_path.trim().is_empty() {
                continue;
            }
            let root = PathBuf::from(&p.workspace_path);
            if !root.is_dir() {
                continue;
            }
            let st_path = root.join("SIDETRACKS.md");
            if seen.insert(st_path.to_string_lossy().to_ascii_lowercase()) {
                sources.push(ActiveSidetrackSource {
                    project_id: p.agy_project_id.clone(),
                    project_name: p.name.clone(),
                    color_icon: p.color_icon.clone(),
                    spine_hex: p.spine_hex.clone(),
                    sidetracks_path: st_path,
                });
            }
        }
        sources
    }

    pub(crate) fn collect_all_workspace_sidetrack_sources(
        &self,
        projects: &[CatalogProjectCard],
    ) -> Vec<ActiveSidetrackSource> {
        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        for p in projects {
            if p.is_sidecar || p.workspace_path.trim().is_empty() {
                continue;
            }
            let root = PathBuf::from(&p.workspace_path);
            if !root.is_dir() {
                continue;
            }
            let st_path = root.join("SIDETRACKS.md");
            if seen.insert(st_path.to_string_lossy().to_ascii_lowercase()) {
                sources.push(ActiveSidetrackSource {
                    project_id: p.agy_project_id.clone(),
                    project_name: p.name.clone(),
                    color_icon: p.color_icon.clone(),
                    spine_hex: p.spine_hex.clone(),
                    sidetracks_path: st_path,
                });
            }
        }
        sources
    }

    /// Builds the complete 3-Tab Cockpit snapshot (Radar & Asks + `< 20` Todos + All 35 Projects + optional `< 15 ms` search).
    pub fn build_cockpit_snapshot(
        &self,
        search_query: Option<&str>,
        notice: Option<String>,
    ) -> Result<CockpitFullSnapshot, String> {
        let now = now_ms();
        let _ = self.refresh_unread_state(None);
        let focus = self.get_cockpit_focus_state()?;
        let mut asks = self.list_cockpit_asks(false)?;
        let overrides = self.load_cockpit_project_overrides()?;
        let (summary_agg, total_chats_indexed) = load_summaries_agg();
        let summaries = load_summary_meta_map(&summaries_db_path());
        let disk_projects = discover_disk_projects();
        let disk_map: HashMap<String, (String, String, bool)> = disk_projects
            .iter()
            .map(|(id, name, ws, sc)| (id.clone(), (name.clone(), ws.clone(), *sc)))
            .collect();

        let (ls_paired, ls_reachable, ls_error, visible_convs) =
            if let Some((ls_addr, csrf)) = self.resolve_ls_creds() {
                match list_ls_conversations_paged(&ls_addr, &csrf, None, false, 4) {
                    Ok(convs) => (true, true, None, convs),
                    Err(e) => (true, false, Some(e), Vec::new()),
                }
            } else {
                (
                    false,
                    false,
                    Some("ConversationService not paired yet — send 1 message in any Antigravity chat to auto-pair.".to_string()),
                    Vec::new(),
                )
            };

        let mut waiting = Vec::new();
        let mut running = Vec::new();
        let mut parked_threads = Vec::new();
        let mut done_visible_count = 0usize;
        let mut stale_done_count = 0usize;
        let mut visible_by_proj: HashMap<String, usize> = HashMap::new();
        let mut running_by_proj: HashMap<String, usize> = HashMap::new();
        let mut waiting_by_proj: HashMap<String, usize> = HashMap::new();

        for c in &visible_convs {
            if is_ls_child_conversation(c, Some(&summaries)) {
                continue;
            }
            let cid = c.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            if cid.is_empty() {
                continue;
            }
            let pid = c.pointer("/metadata/projectId").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("outside-of-project").to_string();
            *visible_by_proj.entry(pid.clone()).or_insert(0) += 1;

            let disk_name = disk_map.get(&pid).map(|x| x.0.as_str()).unwrap_or("");
            let (proj_name, proj_icon, spine_hex, _, _) = Self::decorate_project_meta(&pid, disk_name, &overrides);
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
            let badge = status_badge_for(&code).to_string();
            let full_title = format!("{proj_icon} {badge} {topic}");

            let pinned = c.pointer("/annotations/pinned").and_then(Value::as_bool).unwrap_or(false);
            let starred = c.pointer("/annotations/starred").and_then(Value::as_bool).unwrap_or(false);
            let is_keep = code == "KEEP" || tags.iter().any(|t| t == "keep");
            let is_closed = tags.iter().any(|t| t == "status:closed");
            let is_done = is_closed || code == "DONE" || tags.iter().any(|t| t == "status:done");
            let is_running = c.pointer("/state/runState").and_then(Value::as_str).unwrap_or("") == "RUN_STATE_RUNNING";
            let update_ms = c.pointer("/state/updateTime").and_then(Value::as_str).and_then(parse_rfc3339_ms).unwrap_or(0);
            let age_hours = if update_ms > 0 && now > update_ms { (now - update_ms) as f64 / 3_600_000.0 } else { 0.0 };
            let unread = self.cached_unread_for(&cid);

            if is_done && !is_running {
                done_visible_count += 1;
                if !pinned && !starred && !is_keep && !unread.is_unread && (is_closed || age_hours > crate::agy_hygiene::AUTO_SINK_DONE_HOURS) {
                    stale_done_count += 1;
                }
                continue;
            }
            if is_running {
                *running_by_proj.entry(pid.clone()).or_insert(0) += 1;
                running.push(RadarThreadCard {
                    id: cid, project_id: pid, proj_name, proj_icon, spine_hex, status_code: code,
                    status_badge: badge, topic, full_title, preview: "Agent turn running…".to_string(),
                    ask_type: "Running".to_string(), age_label: format_age_label(update_ms, now),
                    pinned, starred, archived: false, running: true, has_error_tail: false, update_time_ms: update_ms,
                    is_unread: unread.is_unread, marked_as_unread: unread.marked_as_unread,
                    last_user_view_time_ms: unread.last_user_view_time_ms,
                });
                continue;
            }

            let tail = read_transcript_tail_signal(&cid);
            let has_error = tail.as_ref().is_some_and(|t| t.has_error_tail);
            let has_question = tail.as_ref().is_some_and(|t| t.has_question);
            let last_model = tail.as_ref().map(|t| t.last_speaker == "MODEL").unwrap_or(true);
            let preview = tail.map(|t| t.preview).filter(|s| !s.is_empty()).unwrap_or_else(|| raw_title.to_string());
            let is_passive_status = matches!(code.as_str(), "HOLD" | "TODO" | "INFO")
                || tags.iter().any(|t| t == "status:hold" || t == "status:todo" || t == "status:info");
            let needs_you = !is_passive_status && !is_keep && (has_error || has_question || (last_model && matches!(code.as_str(), "WORK" | "PLAN")));
            let ask_type = if has_error { "Error / Blocked" } else if code == "TODO" { "Queued Next" } else if code == "INFO" { "Reference" } else if has_question { "Waiting on Reply" } else if matches!(code.as_str(), "WORK" | "PLAN") { "Turn Finished" } else { "Idle" };

            let card = RadarThreadCard {
                id: cid, project_id: pid.clone(), proj_name, proj_icon, spine_hex, status_code: code,
                status_badge: badge, topic, full_title, preview, ask_type: ask_type.to_string(),
                age_label: format_age_label(update_ms, now), pinned, starred, archived: false,
                running: false, has_error_tail: has_error, update_time_ms: update_ms,
                is_unread: unread.is_unread, marked_as_unread: unread.marked_as_unread,
                last_user_view_time_ms: unread.last_user_view_time_ms,
            };
            if needs_you {
                *waiting_by_proj.entry(pid).or_insert(0) += 1;
                waiting.push(card);
            } else {
                parked_threads.push(card);
            }
        }

        waiting.sort_by(|a, b| {
            b.pinned.cmp(&a.pinned)
                .then_with(|| b.has_error_tail.cmp(&a.has_error_tail))
                .then_with(|| b.update_time_ms.cmp(&a.update_time_ms))
        });
        parked_threads.sort_by(|a, b| {
            b.pinned.cmp(&a.pinned)
                .then_with(|| (b.status_code == "TODO").cmp(&(a.status_code == "TODO")))
                .then_with(|| b.update_time_ms.cmp(&a.update_time_ms))
        });

        let mut projects = Vec::new();
        for (pid, disk_name, disk_ws, is_sidecar) in &disk_projects {
            let (name, color_icon, spine_hex, explicit_lifecycle, ov_ws) = Self::decorate_project_meta(pid, disk_name, &overrides);
            let ws_path = if !ov_ws.is_empty() { ov_ws } else { disk_ws.clone() };
            let agg = summary_agg.get(pid).cloned().unwrap_or_default();
            let vis = visible_by_proj.get(pid).copied().unwrap_or(0);
            let total = agg.total_chats.max(vis);
            let effective = match explicit_lifecycle.as_str() {
                "active" => "active",
                "parked" => "parked",
                "unused" => "unused",
                _ if *is_sidecar || (total == 0 && vis == 0) => "unused",
                _ if vis > 0 => "active",
                _ => "parked",
            };
            let has_sidetracks = !ws_path.is_empty() && Path::new(&ws_path).join("SIDETRACKS.md").is_file();
            projects.push(CatalogProjectCard {
                agy_project_id: pid.clone(), name, color_icon, spine_hex, workspace_path: ws_path,
                is_sidecar: *is_sidecar, lifecycle: effective.to_string(), explicit_lifecycle,
                visible_chats: vis, total_chats: total,
                running_chats: running_by_proj.get(pid).copied().unwrap_or(0),
                waiting_chats: waiting_by_proj.get(pid).copied().unwrap_or(0),
                latest_conversation_id: agg.latest_id, latest_title: agg.latest_title,
                last_modified: agg.last_modified, has_sidetracks,
            });
        }

        projects.sort_by(|a, b| {
            let rank = |s: &str| match s { "active" => 0, "parked" => 1, _ => 2 };
            rank(&a.lifecycle).cmp(&rank(&b.lifecycle))
                .then_with(|| b.visible_chats.cmp(&a.visible_chats))
                .then_with(|| b.total_chats.cmp(&a.total_chats))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        let active_projects_count = projects.iter().filter(|p| p.lifecycle == "active").count();
        let parked_projects_count = projects.iter().filter(|p| p.lifecycle == "parked").count();
        let unused_projects_count = projects.iter().filter(|p| p.lifecycle == "unused").count();

        let active_sources = self.collect_active_sidetrack_sources(&projects);
        let todos_path = (!focus.todos_path.trim().is_empty()).then(|| PathBuf::from(&focus.todos_path));
        let todos = load_todos_snapshot_with_cap(
            todos_path.as_deref(),
            &active_sources,
            None,
            focus.todo_cap,
        );
        let search = search_query.map(str::trim).filter(|q| !q.is_empty())
            .map(|q| self.search_cockpit_catalog(q, &projects, &overrides, &disk_map));

        let mut close_triage = if focus.close_triage_enabled {
            self.compute_close_triage_state(&visible_convs, &overrides, &disk_map, now)
        } else {
            CloseTriageState {
                due: false,
                interval_hours: 4,
                idle_threshold_mins: (crate::agy_hygiene::CLOSE_TRIAGE_IDLE_HOURS * 60.0) as u64,
                next_due_ms: 0,
                candidates: Vec::new(),
            }
        };
        if !focus.close_triage_enabled {
            close_triage.due = false;
        }
        if self.sync_close_triage_hud_card(&close_triage) {
            asks = self.list_cockpit_asks(false)?;
        }

        let token_burn = Some(self.get_token_burn_snapshot(false));

        Ok(CockpitFullSnapshot {
            ok: true, fast_todos_only: false, ls_paired, ls_reachable, ls_error, focus, asks, waiting, running,
            parked_threads, close_triage, done_visible_count, stale_done_count, todos, projects,
            active_projects_count, parked_projects_count, unused_projects_count,
            total_chats_indexed, token_burn, search, notice,
        })
    }

    /// `< 2 ms` zero-RPC Todos & Active Projects snapshot (bypasses LanguageServer ConversationService paging for instant checkbox clicks, `open_todos`, `manage_todos`, and HUD `/api/cockpit/hud`).
    pub fn build_fast_todos_snapshot(
        &self,
        notice: Option<String>,
    ) -> Result<CockpitFullSnapshot, String> {
        let focus = self.get_cockpit_focus_state()?;
        let asks = self.list_cockpit_asks(false)?;
        let overrides = self.load_cockpit_project_overrides()?;
        let disk_projects = discover_disk_projects();

        let mut projects = Vec::new();
        for (pid, disk_name, disk_ws, is_sidecar) in &disk_projects {
            let (name, color_icon, spine_hex, explicit_lifecycle, ov_ws) =
                Self::decorate_project_meta(pid, disk_name, &overrides);
            let ws_path = if !ov_ws.is_empty() { ov_ws } else { disk_ws.clone() };
            let has_sidetracks = !ws_path.is_empty() && Path::new(&ws_path).join("SIDETRACKS.md").is_file();
            let effective = match explicit_lifecycle.as_str() {
                "active" => "active",
                "parked" => "parked",
                "unused" => "unused",
                _ if *is_sidecar => "unused",
                _ if has_sidetracks => "active",
                _ => "parked",
            };
            projects.push(CatalogProjectCard {
                agy_project_id: pid.clone(),
                name,
                color_icon,
                spine_hex,
                workspace_path: ws_path,
                is_sidecar: *is_sidecar,
                lifecycle: effective.to_string(),
                explicit_lifecycle,
                has_sidetracks,
                ..CatalogProjectCard::default()
            });
        }
        projects.sort_by(|a, b| {
            let rank = |s: &str| match s { "active" => 0, "parked" => 1, _ => 2 };
            rank(&a.lifecycle)
                .cmp(&rank(&b.lifecycle))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        let active_projects_count = projects.iter().filter(|p| p.lifecycle == "active").count();
        let parked_projects_count = projects.iter().filter(|p| p.lifecycle == "parked").count();
        let unused_projects_count = projects.iter().filter(|p| p.lifecycle == "unused").count();
        let active_sources = self.collect_active_sidetrack_sources(&projects);
        let todos_path =
            (!focus.todos_path.trim().is_empty()).then(|| PathBuf::from(&focus.todos_path));
        let todos = load_todos_snapshot_with_cap(
            todos_path.as_deref(),
            &active_sources,
            notice.clone(),
            focus.todo_cap,
        );

        Ok(CockpitFullSnapshot {
            ok: true,
            fast_todos_only: true,
            focus,
            asks,
            todos,
            projects,
            active_projects_count,
            parked_projects_count,
            unused_projects_count,
            notice,
            ..CockpitFullSnapshot::default()
        })
    }

    /// Executes `< 15 ms` read-only FTS5 + title search across all 35 projects and `conversation_summaries.db`.
    pub fn search_cockpit_catalog(
        &self,
        raw_query: &str,
        projects: &[CatalogProjectCard],
        overrides: &HashMap<String, CockpitProjectOverride>,
        disk_map: &HashMap<String, (String, String, bool)>,
    ) -> CockpitSearchResponse {
        let started = Instant::now();
        let q = raw_query.trim();
        let lower_q = q.to_ascii_lowercase();

        let matched_projects: Vec<CatalogProjectCard> = projects
            .iter()
            .filter(|p| {
                p.name.to_ascii_lowercase().contains(&lower_q)
                    || p.workspace_path.to_ascii_lowercase().contains(&lower_q)
                    || p.agy_project_id.to_ascii_lowercase().contains(&lower_q)
            })
            .cloned()
            .collect();

        let mut matched_chats = Vec::new();
        if let Ok(conn) = Connection::open_with_flags(
            summaries_db_path(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let _ = conn.busy_timeout(Duration::from_millis(800));
            let fts_tokens: Vec<String> = q
                .split_whitespace()
                .map(|tok| tok.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect::<String>())
                .filter(|t| !t.is_empty())
                .map(|t| format!("\"{t}\"*"))
                .collect();

            if !fts_tokens.is_empty() {
                let fts_expr = fts_tokens.join(" AND ");
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT s.conversation_id, s.project_id, s.title, s.preview, s.step_count, s.last_modified_time, MAX(CAST(f.archived AS INTEGER))
                     FROM conversations_fts f
                     JOIN conversation_summaries s ON s.conversation_id = f.conversation_id
                     WHERE conversations_fts MATCH ?1 AND COALESCE(s.parent_conversation_id, '') = '' AND COALESCE(s.nesting_depth, 0) = 0 AND COALESCE(s.agent_name, '') = ''
                     GROUP BY s.conversation_id
                     ORDER BY s.last_modified_time DESC LIMIT 35",
                ) && let Ok(rows) = stmt.query_map(params![fts_expr], |r| {
                    Ok((
                        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?,
                        r.get::<_, i64>(6).unwrap_or(0) != 0,
                    ))
                }) {
                    for (cid, raw_pid, title, preview, step_count, lmt, archived) in rows.flatten() {
                        let pid = if raw_pid.is_empty() { "outside-of-project".to_string() } else { raw_pid };
                        let disk_name = disk_map.get(&pid).map(|x| x.0.as_str()).unwrap_or("");
                        let (proj_name, proj_icon, spine_hex, _, _) = Self::decorate_project_meta(&pid, disk_name, overrides);
                        let unread = self.cached_unread_for(&cid);
                        matched_chats.push(SearchChatHit {
                            conversation_id: cid, project_id: pid, proj_name, proj_icon, spine_hex,
                            title, preview: preview.chars().take(160).collect(), step_count, archived, last_modified: lmt,
                            is_unread: unread.is_unread, marked_as_unread: unread.marked_as_unread,
                            last_user_view_time_ms: unread.last_user_view_time_ms,
                        });
                    }
                }
            }
            if matched_chats.is_empty() {
                let like_pat = format!("%{lower_q}%");
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT conversation_id, project_id, title, preview, step_count, last_modified_time
                     FROM conversation_summaries
                     WHERE COALESCE(parent_conversation_id, '') = '' AND COALESCE(nesting_depth, 0) = 0 AND COALESCE(agent_name, '') = ''
                       AND (LOWER(title) LIKE ?1 OR LOWER(preview) LIKE ?1)
                     ORDER BY last_modified_time DESC LIMIT 25",
                ) && let Ok(rows) = stmt.query_map(params![like_pat], |r| {
                    Ok((
                        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, String>(5)?,
                    ))
                }) {
                    for (cid, raw_pid, title, preview, step_count, lmt) in rows.flatten() {
                        let pid = if raw_pid.is_empty() { "outside-of-project".to_string() } else { raw_pid };
                        let disk_name = disk_map.get(&pid).map(|x| x.0.as_str()).unwrap_or("");
                        let (proj_name, proj_icon, spine_hex, _, _) = Self::decorate_project_meta(&pid, disk_name, overrides);
                        let unread = self.cached_unread_for(&cid);
                        matched_chats.push(SearchChatHit {
                            conversation_id: cid, project_id: pid, proj_name, proj_icon, spine_hex,
                            title, preview: preview.chars().take(160).collect(), step_count, archived: false, last_modified: lmt,
                            is_unread: unread.is_unread, marked_as_unread: unread.marked_as_unread,
                            last_user_view_time_ms: unread.last_user_view_time_ms,
                        });
                    }
                }
            }
        }

        CockpitSearchResponse {
            query: q.to_string(),
            elapsed_us: started.elapsed().as_micros() as u64,
            matched_projects,
            matched_chats,
        }
    }
}
