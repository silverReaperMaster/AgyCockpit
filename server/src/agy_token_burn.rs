//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_token_burn.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Native Rust Antigravity live Carbon Coordinator Slot Alarm (`<=10m` active top-level chats) + configurable Active Chats window (`10m` / `1h` / `4h`) + token burn telemetry with incremental `(mtime, size)` transcript caching.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep scanning strictly read-only over `%USERPROFILE%\.gemini\antigravity\brain\*\.system_generated\logs\transcript.jsonl` and `conversation_summaries.db`.
//!    - Do:        Count a chat as "on Carbon" ONLY if its latest model turn is Carbon, it had interaction within the Carbon alarm window (`10m`) or is running, and it is top-level & unarchived.
//!    - Never:     Never spawn external Python/shell subprocesses for periodic token burn refreshes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agy_cockpit::now_ms;
use crate::agy_radar_parse::{
    brain_dir_path, parse_rfc3339_ms, parse_rfc3339_ns, summaries_db_path,
};

pub const DEFAULT_CARBON_CHAT_CAP: usize = 2;
pub const CARBON_ALARM_WINDOW_MINS: u64 = 10;
pub const DEFAULT_ACTIVE_WINDOW_MINS: u64 = 10;

pub fn normalize_active_window_mins(mins: u64) -> u64 {
    match mins {
        60 => 60,
        240 => 240,
        _ => DEFAULT_ACTIVE_WINDOW_MINS,
    }
}

pub fn format_window_preset_short(mins: u64) -> &'static str {
    match normalize_active_window_mins(mins) {
        60 => "1h",
        240 => "4h",
        _ => "10m",
    }
}

const DEFAULT_DAYS_WINDOW: u64 = 7;
const TOP_CONVS_LIMIT: usize = 6;
const COMPACT_CANDIDATES_LIMIT: usize = 5;
const BURN_10M_TOP_BURNERS: usize = 5;
const BURN_10M_MAX_SUBAGENTS_PER_PARENT: usize = 4;
const BURN_10M_BUCKET_MS: u64 = 2 * 60_000;
const REFERENCE_INPUT_RATE: f64 = 3.00;
const BLOAT_LATEST_CONTEXT_THRESHOLD: u64 = 180_000;
const COLD_CACHE_HIT_THRESHOLD_PCT: f64 = 88.0;
const COLD_CACHE_FRESH_PER_TURN_THRESHOLD: u64 = 25_000;

fn is_high_tier_model(raw_model: &str, is_carbon: bool) -> bool {
    let low = raw_model.to_ascii_lowercase();
    is_carbon
        || low.contains("high")
        || low.contains("opus")
        || low.contains("o3")
        || low.contains("gpt-5")
        || low.contains("ultra")
        || (low.contains("pro") && !low.contains("flash"))
}

fn compute_cache_hit_pct(fresh_in: u64, cache_read: u64) -> f64 {
    let denom = fresh_in.saturating_add(cache_read);
    if denom == 0 {
        0.0
    } else {
        round1((cache_read as f64 / denom as f64) * 100.0)
    }
}

const MS_PER_HOUR: u64 = 3_600_000;
const MS_PER_DAY: u64 = 86_400_000;

/// Relative quota-pressure weights per 1M tokens `(fresh_in, cache_read_10pct, output)`.
const MODEL_RATES: &[(&str, (f64, f64, f64), &str)] = &[
    ("carbon", (4.00, 0.40, 20.00), "Gemini 4 Carbon"),
    ("neon", (3.00, 0.30, 15.00), "Gemini 4 Neon"),
    ("hydrogen", (0.50, 0.05, 2.50), "Gemini 4 Hydrogen"),
    ("helium", (3.00, 0.30, 15.00), "Gemini Helium"),
    ("opus", (15.00, 1.50, 75.00), "Claude Opus"),
    ("sonnet", (3.00, 0.30, 15.00), "Claude Sonnet"),
    ("haiku", (0.80, 0.08, 4.00), "Claude Haiku"),
    ("gemini-2.5-pro", (1.25, 0.13, 10.00), "Gemini 2.5 Pro"),
    ("gemini-2.5-flash", (0.30, 0.03, 2.50), "Gemini 2.5 Flash"),
    ("gpt-5", (5.00, 0.50, 20.00), "GPT-5"),
    ("o3", (10.00, 1.00, 40.00), "o3"),
];
const DEFAULT_RATE: (f64, f64, f64) = (3.00, 0.30, 15.00);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActiveChildChat {
    pub conversation_id: String,
    #[serde(default)]
    pub agent_name: String,
    pub label: String,
    pub model: String,
    #[serde(default)]
    pub is_carbon: bool,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub last_turn_age_secs: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActiveCarbonChat {
    pub conversation_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    pub label: String,
    pub model: String,
    pub turns_10m: u64,
    pub last_turn_age_secs: u64,
    #[serde(default)]
    pub events_10m: u64,
    #[serde(default)]
    pub is_carbon: bool,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub recently_renamed: bool,
    #[serde(default)]
    pub prev_label: String,
    #[serde(default)]
    pub total_turns: u64,
    #[serde(default)]
    pub avg_context: u64,
    #[serde(default)]
    pub cache_hit_pct: f64,
    #[serde(default)]
    pub fresh_per_turn: u64,
    #[serde(default)]
    pub is_high_tier: bool,
    #[serde(default)]
    pub is_bloated: bool,
    #[serde(default)]
    pub is_cold_cache: bool,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(default)]
    pub marked_as_unread: bool,
    #[serde(default)]
    pub is_waiting: bool,
    #[serde(default)]
    pub last_user_view_time_ms: Option<i64>,
    #[serde(default)]
    pub running_child_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_children: Vec<ActiveChildChat>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBurnGuardrail {
    /// `"RED_CARBON_ALARM" | "YELLOW_CARBON_FULL" | "GREEN_OK"`
    pub status: String,
    pub label: String,
    pub active_carbon_count: usize,
    pub carbon_chat_cap: usize,
    pub active_chats_10m: usize,
    pub active_window_mins: u64,
    pub carbon_24h_weight_pct: f64,
    pub carbon_24h_turns: u64,
    pub total_24h_turns: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBurnBucket {
    pub convs: usize,
    pub turns: u64,
    pub fresh_in: u64,
    pub cache_read: u64,
    pub cache_hit_pct: f64,
    pub out: u64,
    pub api_equiv_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBurnModelRow {
    pub model: String,
    pub turns: u64,
    pub fresh_in: u64,
    pub cache_read: u64,
    pub out: u64,
    pub weight_pct: f64,
    pub api_equiv_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBurnConvRow {
    pub conversation_id: String,
    pub label: String,
    pub turns: u64,
    pub carbon_turns: u64,
    pub avg_context: u64,
    pub fresh_in: u64,
    pub cache_read: u64,
    pub out: u64,
    pub api_equiv_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Burn10mChildDto {
    pub conversation_id: String,
    pub label: String,
    #[serde(default)]
    pub agent_name: String,
    pub model: String,
    pub is_carbon: bool,
    pub turns: u64,
    pub weighted_tokens: u64,
    pub share_pct: f64,
    pub avg_context: u64,
    pub api_equiv_usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Burn10mBurnerDto {
    pub conversation_id: String,
    pub label: String,
    pub model: String,
    pub is_carbon: bool,
    pub turns: u64,
    pub weighted_tokens: u64,
    pub share_pct: f64,
    pub avg_context: u64,
    pub api_equiv_usd: f64,
    #[serde(default)]
    pub cache_hit_pct: f64,
    #[serde(default)]
    pub fresh_per_turn: u64,
    #[serde(default)]
    pub is_high_tier: bool,
    #[serde(default)]
    pub is_bloated: bool,
    #[serde(default)]
    pub is_cold_cache: bool,
    #[serde(default)]
    pub subagent_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<Burn10mChildDto>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenBurnSnapshot {
    pub generated_at_ms: u64,
    pub scan_elapsed_ms: u64,
    pub transcript_files: usize,
    pub days_window: u64,
    pub guardrail: TokenBurnGuardrail,
    #[serde(default)]
    pub active_chats: Vec<ActiveCarbonChat>,
    pub active_carbon_chats: Vec<ActiveCarbonChat>,
    #[serde(default)]
    pub win_10m: TokenBurnBucket,
    #[serde(default)]
    pub weighted_10m_tokens: u64,
    #[serde(default)]
    pub buckets_10m_2m: [u64; 5],
    #[serde(default)]
    pub top_burners_10m: Vec<Burn10mBurnerDto>,
    pub win_5h: TokenBurnBucket,
    pub win_24h: TokenBurnBucket,
    pub win_7d: TokenBurnBucket,
    pub win_all: TokenBurnBucket,
    pub models_24h: Vec<TokenBurnModelRow>,
    pub top_conversations: Vec<TokenBurnConvRow>,
    pub compact_candidates: Vec<TokenBurnConvRow>,
}

/// Lightweight telemetry slice shipped inside `GET /api/cockpit/hud` for the Monitor-2 Win32 HUD strip.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HudTokenBurnDto {
    pub status: String,
    pub active_carbon_count: usize,
    pub carbon_chat_cap: usize,
    pub active_chats_10m: usize,
    pub active_window_mins: u64,
    #[serde(default)]
    pub active_chat_names: Vec<String>,
    pub active_carbon_names: Vec<String>,
    pub carbon_24h_weight_pct: f64,
    pub cache_hit_5h_pct: f64,
    pub turns_5h: u64,
    pub compact_count: usize,
    #[serde(default)]
    pub weighted_10m_tokens: u64,
    #[serde(default)]
    pub buckets_10m_2m: [u64; 5],
    #[serde(default)]
    pub fresh_in_10m: u64,
    #[serde(default)]
    pub cache_read_10m: u64,
    #[serde(default)]
    pub out_10m: u64,
    #[serde(default)]
    pub cache_hit_10m_pct: f64,
    #[serde(default)]
    pub api_equiv_10m_usd: f64,
    #[serde(default)]
    pub top_burners_10m: Vec<Burn10mBurnerDto>,
    pub generated_at_ms: u64,
}

impl From<&TokenBurnSnapshot> for HudTokenBurnDto {
    fn from(s: &TokenBurnSnapshot) -> Self {
        Self {
            status: s.guardrail.status.clone(),
            active_carbon_count: s.guardrail.active_carbon_count,
            carbon_chat_cap: s.guardrail.carbon_chat_cap,
            active_chats_10m: s.guardrail.active_chats_10m,
            active_window_mins: s.guardrail.active_window_mins,
            active_chat_names: s
                .active_chats
                .iter()
                .take(4)
                .map(|c| if c.is_carbon { format!("[C] {}", c.label) } else { c.label.clone() })
                .collect(),
            active_carbon_names: s
                .active_carbon_chats
                .iter()
                .take(4)
                .map(|c| c.label.clone())
                .collect(),
            carbon_24h_weight_pct: s.guardrail.carbon_24h_weight_pct,
            cache_hit_5h_pct: s.win_5h.cache_hit_pct,
            turns_5h: s.win_5h.turns,
            compact_count: s.compact_candidates.len(),
            weighted_10m_tokens: s.weighted_10m_tokens,
            buckets_10m_2m: s.buckets_10m_2m,
            fresh_in_10m: s.win_10m.fresh_in,
            cache_read_10m: s.win_10m.cache_read,
            out_10m: s.win_10m.out,
            cache_hit_10m_pct: s.win_10m.cache_hit_pct,
            api_equiv_10m_usd: s.win_10m.api_equiv_usd,
            top_burners_10m: s.top_burners_10m.clone(),
            generated_at_ms: s.generated_at_ms,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SummaryMeta {
    pub title: String,
    pub project_id: String,
    pub source: String,
    pub step_count: i64,
    pub parent_conversation_id: String,
    pub agent_name: String,
    pub raw_status: String,
    pub last_modified_ns: Option<i64>,
    pub last_modified_ms: Option<i64>,
    pub is_child: bool,
    pub archived: bool,
    pub is_running: bool,
}

const MAX_RUNNING_CHILDREN_PER_PARENT: usize = 32;

fn is_canonical_ascii_uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, &b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// Extracts parent/root UUID from `conversation_summaries.raw_summary` protobuf blob
/// (field 5 `*$<uuid>` = direct parent, field 6 `2$<uuid>` = root/workflow parent).
/// Ignores self-references where `root_conversation_id == conv_id`.
pub(crate) fn extract_parent_uuid_from_raw_summary(conv_id: &str, raw_blob: &[u8]) -> Option<String> {
    if raw_blob.len() < 38 {
        return None;
    }
    let mut root_fallback: Option<String> = None;
    for i in 0..=raw_blob.len() - 38 {
        let tag = [raw_blob[i], raw_blob[i + 1]];
        if tag != [0x2a, 0x24] && tag != [0x32, 0x24] {
            continue;
        }
        let slice = &raw_blob[i + 2..i + 38];
        if !is_canonical_ascii_uuid(slice) {
            continue;
        }
        let Ok(cand) = std::str::from_utf8(slice) else {
            continue;
        };
        if cand.eq_ignore_ascii_case(conv_id) {
            continue;
        }
        if tag == [0x2a, 0x24] {
            return Some(cand.to_string());
        }
        if root_fallback.is_none() {
            root_fallback = Some(cand.to_string());
        }
    }
    root_fallback
}

/// Returns true when a LanguageServer `ConversationService` JSON entry is a subagent or `run_workflow` child.
pub(crate) fn is_ls_child_conversation(
    c: &Value,
    summaries: Option<&HashMap<String, SummaryMeta>>,
) -> bool {
    let cid = c.get("id").and_then(Value::as_str).unwrap_or("").trim();
    if c.pointer("/metadata/parentConversationId")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if c.pointer("/metadata/agentName")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if c.pointer("/metadata/subagentType")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if let Some(root_id) = c
        .pointer("/metadata/rootConversationId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !cid.is_empty()
        && !root_id.eq_ignore_ascii_case(cid)
    {
        return true;
    }
    if let Some(map) = summaries
        && !cid.is_empty()
        && map.get(cid).is_some_and(|m| m.is_child)
    {
        return true;
    }
    false
}

pub(crate) fn load_summary_meta_map(db_path: &Path) -> HashMap<String, SummaryMeta> {
    let mut map = HashMap::new();
    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return map;
    };
    let _ = conn.busy_timeout(Duration::from_millis(600));

    let loaded_13 = conn
        .prepare(
            "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status, not_fully_idle, killed, project_id, agent_name, last_modified_time, source, step_count, raw_summary
             FROM conversation_summaries",
        )
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1).unwrap_or_default(),
                    r.get::<_, String>(2).unwrap_or_default(),
                    r.get::<_, i64>(3).unwrap_or(0),
                    r.get::<_, String>(4).unwrap_or_default(),
                    r.get::<_, i64>(5).unwrap_or(0),
                    r.get::<_, i64>(6).unwrap_or(0),
                    r.get::<_, String>(7).unwrap_or_default(),
                    r.get::<_, String>(8).unwrap_or_default(),
                    r.get::<_, String>(9).unwrap_or_default(),
                    r.get::<_, String>(10).unwrap_or_default(),
                    r.get::<_, i64>(11).unwrap_or(0),
                    r.get::<_, Vec<u8>>(12).unwrap_or_default(),
                ))
            })?;
            for (cid, title, parent, depth, status, not_idle, killed, project_id, agent_name, lmt_raw, source, step_count, raw_summary) in rows.flatten() {
                let agent_clean = agent_name.trim().to_string();
                let mut parent_clean = parent.trim().to_string();
                if parent_clean.is_empty()
                    && let Some(recovered) = extract_parent_uuid_from_raw_summary(&cid, &raw_summary)
                {
                    parent_clean = recovered;
                }
                let is_child = !parent_clean.is_empty() || !agent_clean.is_empty() || depth > 0 || killed != 0;
                let last_modified_ns = parse_rfc3339_ns(&lmt_raw);
                let last_modified_ms = last_modified_ns.map(|ns| ns / 1_000_000);
                let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
                map.insert(
                    cid,
                    SummaryMeta {
                        title,
                        project_id,
                        source,
                        step_count,
                        parent_conversation_id: parent_clean,
                        agent_name: agent_clean,
                        raw_status: status,
                        last_modified_ns,
                        last_modified_ms,
                        is_child,
                        archived: false,
                        is_running,
                    },
                );
            }
            Ok(())
        })
        .is_ok();

    let loaded_12 = loaded_13
        || conn
            .prepare(
                "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status, not_fully_idle, killed, project_id, agent_name, last_modified_time, source, step_count
                 FROM conversation_summaries",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, String>(2).unwrap_or_default(),
                        r.get::<_, i64>(3).unwrap_or(0),
                        r.get::<_, String>(4).unwrap_or_default(),
                        r.get::<_, i64>(5).unwrap_or(0),
                        r.get::<_, i64>(6).unwrap_or(0),
                        r.get::<_, String>(7).unwrap_or_default(),
                        r.get::<_, String>(8).unwrap_or_default(),
                        r.get::<_, String>(9).unwrap_or_default(),
                        r.get::<_, String>(10).unwrap_or_default(),
                        r.get::<_, i64>(11).unwrap_or(0),
                    ))
                })?;
                for (cid, title, parent, depth, status, not_idle, killed, project_id, agent_name, lmt_raw, source, step_count) in rows.flatten() {
                    let agent_clean = agent_name.trim().to_string();
                    let parent_clean = parent.trim().to_string();
                    let is_child = !parent_clean.is_empty() || !agent_clean.is_empty() || depth > 0 || killed != 0;
                    let last_modified_ns = parse_rfc3339_ns(&lmt_raw);
                    let last_modified_ms = last_modified_ns.map(|ns| ns / 1_000_000);
                    let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
                    map.insert(
                        cid,
                        SummaryMeta {
                            title,
                            project_id,
                            source,
                            step_count,
                            parent_conversation_id: parent_clean,
                            agent_name: agent_clean,
                            raw_status: status,
                            last_modified_ns,
                            last_modified_ms,
                            is_child,
                            archived: false,
                            is_running,
                        },
                    );
                }
                Ok(())
            })
            .is_ok();

    let loaded_10 = loaded_12
        || conn
            .prepare(
                "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status, not_fully_idle, killed, project_id, agent_name, last_modified_time
                 FROM conversation_summaries",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, String>(2).unwrap_or_default(),
                        r.get::<_, i64>(3).unwrap_or(0),
                        r.get::<_, String>(4).unwrap_or_default(),
                        r.get::<_, i64>(5).unwrap_or(0),
                        r.get::<_, i64>(6).unwrap_or(0),
                        r.get::<_, String>(7).unwrap_or_default(),
                        r.get::<_, String>(8).unwrap_or_default(),
                        r.get::<_, String>(9).unwrap_or_default(),
                    ))
                })?;
                for (cid, title, parent, depth, status, not_idle, killed, project_id, agent_name, lmt_raw) in rows.flatten() {
                    let agent_clean = agent_name.trim().to_string();
                    let parent_clean = parent.trim().to_string();
                    let is_child = !parent_clean.is_empty() || !agent_clean.is_empty() || depth > 0 || killed != 0;
                    let last_modified_ns = parse_rfc3339_ns(&lmt_raw);
                    let last_modified_ms = last_modified_ns.map(|ns| ns / 1_000_000);
                    let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
                    map.insert(
                        cid,
                        SummaryMeta {
                            title,
                            project_id,
                            source: String::new(),
                            step_count: 1,
                            parent_conversation_id: parent_clean,
                            agent_name: agent_clean,
                            raw_status: status,
                            last_modified_ns,
                            last_modified_ms,
                            is_child,
                            archived: false,
                            is_running,
                        },
                    );
                }
                Ok(())
            })
            .is_ok();

    let loaded_9 = loaded_10
        || conn
            .prepare(
                "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status, not_fully_idle, killed, project_id, agent_name
                 FROM conversation_summaries",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, String>(2).unwrap_or_default(),
                        r.get::<_, i64>(3).unwrap_or(0),
                        r.get::<_, String>(4).unwrap_or_default(),
                        r.get::<_, i64>(5).unwrap_or(0),
                        r.get::<_, i64>(6).unwrap_or(0),
                        r.get::<_, String>(7).unwrap_or_default(),
                        r.get::<_, String>(8).unwrap_or_default(),
                    ))
                })?;
                for (cid, title, parent, depth, status, not_idle, killed, project_id, agent_name) in rows.flatten() {
                    let agent_clean = agent_name.trim().to_string();
                    let parent_clean = parent.trim().to_string();
                    let is_child = !parent_clean.is_empty() || !agent_clean.is_empty() || depth > 0 || killed != 0;
                    let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
                    map.insert(
                        cid,
                        SummaryMeta {
                            title,
                            project_id,
                            source: String::new(),
                            step_count: 1,
                            parent_conversation_id: parent_clean,
                            agent_name: agent_clean,
                            raw_status: status,
                            last_modified_ns: None,
                            last_modified_ms: None,
                            is_child,
                            archived: false,
                            is_running,
                        },
                    );
                }
                Ok(())
            })
            .is_ok();

    let loaded_7 = loaded_9
        || conn
            .prepare(
                "SELECT conversation_id, title, parent_conversation_id, nesting_depth, status, not_fully_idle, killed, project_id
                 FROM conversation_summaries",
            )
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, String>(2).unwrap_or_default(),
                        r.get::<_, i64>(3).unwrap_or(0),
                        r.get::<_, String>(4).unwrap_or_default(),
                        r.get::<_, i64>(5).unwrap_or(0),
                        r.get::<_, i64>(6).unwrap_or(0),
                        r.get::<_, String>(7).unwrap_or_default(),
                    ))
                })?;
                for (cid, title, parent, depth, status, not_idle, killed, project_id) in rows.flatten() {
                    let parent_clean = parent.trim().to_string();
                    let is_child = !parent_clean.is_empty() || depth > 0 || killed != 0;
                    let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
                    map.insert(
                        cid,
                        SummaryMeta {
                            title,
                            project_id,
                            source: String::new(),
                            step_count: 1,
                            parent_conversation_id: parent_clean,
                            agent_name: String::new(),
                            raw_status: status,
                            last_modified_ns: None,
                            last_modified_ms: None,
                            is_child,
                            archived: false,
                            is_running,
                        },
                    );
                }
                Ok(())
            })
            .is_ok();

    if !loaded_7
        && let Ok(mut stmt) = conn.prepare(
            "SELECT conversation_id, title, parent_conversation_id, nesting_depth FROM conversation_summaries",
        )
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, i64>(3).unwrap_or(0),
            ))
        })
    {
        for (cid, title, parent, depth) in rows.flatten() {
            let parent_clean = parent.trim().to_string();
            let is_child = !parent_clean.is_empty() || depth > 0;
            map.insert(
                cid,
                SummaryMeta {
                    title,
                    parent_conversation_id: parent_clean,
                    is_child,
                    ..SummaryMeta::default()
                },
            );
        }
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, MAX(CAST(archived AS INTEGER)) FROM conversations_fts GROUP BY conversation_id",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1).unwrap_or(0) != 0))
    }) {
        for (cid, archived) in rows.flatten() {
            map.entry(cid).or_default().archived = archived;
        }
    }
    map
}

#[derive(Debug, Clone)]
struct ParsedTurn {
    ts_ms: Option<u64>,
    raw_model: String,
    fresh_in: u64,
    cache_read: u64,
    out: u64,
    cost: f64,
    is_carbon: bool,
}

#[derive(Debug, Clone)]
struct CachedTranscript {
    conv_id: String,
    file_len: u64,
    modified_ms: u64,
    label: String,
    activity_ts_ms: Vec<u64>,
    turns: Vec<ParsedTurn>,
}

#[derive(Default)]
struct TokenBurnCacheInner {
    files: HashMap<PathBuf, CachedTranscript>,
    latest: Option<TokenBurnSnapshot>,
}

/// Thread-safe incremental transcript cache embedded in `CockpitStore`.
#[derive(Clone, Default)]
pub struct TokenBurnCache {
    inner: Arc<Mutex<TokenBurnCacheInner>>,
}

impl TokenBurnCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn latest(&self) -> Option<TokenBurnSnapshot> {
        self.inner.lock().ok().and_then(|g| g.latest.clone())
    }

    /// Incrementally scans `brain_dir`, re-parsing only modified transcripts, and returns `(snapshot, changed)`.
    pub fn refresh_from_dir(
        &self,
        brain_dir: &Path,
        summaries_meta: &HashMap<String, SummaryMeta>,
        now: u64,
        carbon_cap: usize,
        active_window_mins: u64,
        authoritative_meta: bool,
    ) -> (TokenBurnSnapshot, bool) {
        let start = std::time::Instant::now();
        let discovered = discover_transcript_files(brain_dir);

        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        let mut live_paths: HashSet<PathBuf> = HashSet::with_capacity(discovered.len());
        for (path, conv_id, file_len, modified_ms) in discovered {
            live_paths.insert(path.clone());
            let needs_parse = match guard.files.get(&path) {
                Some(entry) => entry.file_len != file_len || entry.modified_ms != modified_ms,
                None => true,
            };
            if needs_parse && let Some(parsed) = parse_transcript_file(&path, conv_id, file_len, modified_ms) {
                guard.files.insert(path, parsed);
            }
        }
        guard.files.retain(|p, _| live_paths.contains(p));

        let win_mins = normalize_active_window_mins(active_window_mins);
        let mut snap = aggregate_snapshot(
            &guard.files,
            summaries_meta,
            now,
            DEFAULT_DAYS_WINDOW,
            carbon_cap.clamp(1, 10),
            win_mins,
            authoritative_meta,
        );
        snap.scan_elapsed_ms = start.elapsed().as_millis() as u64;

        let changed = match &guard.latest {
            Some(prev) => {
                prev.guardrail.status != snap.guardrail.status
                    || prev.guardrail.active_carbon_count != snap.guardrail.active_carbon_count
                    || prev.guardrail.carbon_chat_cap != snap.guardrail.carbon_chat_cap
                    || prev.guardrail.active_chats_10m != snap.guardrail.active_chats_10m
                    || prev.guardrail.active_window_mins != snap.guardrail.active_window_mins
                    || prev.active_chats.len() != snap.active_chats.len()
                    || prev.weighted_10m_tokens != snap.weighted_10m_tokens
                    || prev.buckets_10m_2m != snap.buckets_10m_2m
                    || prev.top_burners_10m != snap.top_burners_10m
                    || prev.win_5h.turns != snap.win_5h.turns
                    || prev.compact_candidates.len() != snap.compact_candidates.len()
                    || prev
                        .active_chats
                        .iter()
                        .map(|c| {
                            (
                                &c.conversation_id,
                                &c.label,
                                &c.model,
                                c.turns_10m,
                                c.events_10m,
                                c.is_carbon,
                                c.is_running,
                                c.is_bloated,
                                c.is_cold_cache,
                                c.total_turns,
                                c.avg_context / 1_000,
                                c.last_turn_age_secs / 60,
                            )
                        })
                        .ne(snap.active_chats.iter().map(|c| {
                            (
                                &c.conversation_id,
                                &c.label,
                                &c.model,
                                c.turns_10m,
                                c.events_10m,
                                c.is_carbon,
                                c.is_running,
                                c.is_bloated,
                                c.is_cold_cache,
                                c.total_turns,
                                c.avg_context / 1_000,
                                c.last_turn_age_secs / 60,
                            )
                        }))
                    || prev
                        .active_chats
                        .iter()
                        .map(|c| (c.running_child_count, &c.running_children))
                        .ne(snap
                            .active_chats
                            .iter()
                            .map(|c| (c.running_child_count, &c.running_children)))
            }
            None => true,
        };
        guard.latest = Some(snap.clone());
        (snap, changed)
    }

    pub fn refresh_default(&self, carbon_cap: usize, active_window_mins: u64) -> (TokenBurnSnapshot, bool) {
        let summaries_meta = load_summary_meta_map(&summaries_db_path());
        let authoritative = !summaries_meta.is_empty();
        self.refresh_from_dir(
            &brain_dir_path(),
            &summaries_meta,
            now_ms(),
            carbon_cap,
            active_window_mins,
            authoritative,
        )
    }
}

pub fn model_family(raw_model: &str) -> (&str, (f64, f64, f64)) {
    let low = raw_model.to_ascii_lowercase();
    for &(key, rate, label) in MODEL_RATES {
        if low.contains(key) {
            return (label, rate);
        }
    }
    if raw_model.trim().is_empty() {
        ("Unknown", DEFAULT_RATE)
    } else {
        (raw_model, DEFAULT_RATE)
    }
}

pub fn human_model_name(raw_model: &str) -> String {
    let low = raw_model.to_ascii_lowercase();
    let (fam, _) = model_family(raw_model);
    let tier = if low.contains("xhigh") { " (xHigh)" }
        else if low.contains("high") { " (High)" }
        else if low.contains("medium") { " (Medium)" }
        else if low.contains("low") { " (Low)" }
        else { "" };
    if !tier.is_empty() && fam != raw_model { format!("{fam}{tier}") } else { fam.to_string() }
}

pub fn api_equiv_cost(raw_model: &str, fresh_in: u64, cache_read: u64, out: u64) -> f64 {
    let (_, (r_in, r_cache, r_out)) = model_family(raw_model);
    (fresh_in as f64 * r_in + cache_read as f64 * r_cache + out as f64 * r_out) / 1_000_000.0
}

/// Model-weighted effective tokens normalized to standard 1x input rate (`Neon`/`Helium` = $3/1M).
pub fn weighted_effective_tokens_from_cost(cost_usd: f64) -> u64 {
    (cost_usd * (1_000_000.0 / REFERENCE_INPUT_RATE)).round().max(0.0) as u64
}

fn round1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }
fn round2(v: f64) -> f64 { (v * 100.0).round() / 100.0 }

fn discover_transcript_files(brain_dir: &Path) -> Vec<(PathBuf, String, u64, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(brain_dir) else { return out; };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) { continue; }
        let conv_id = entry.file_name().to_string_lossy().to_string();
        let path = entry.path().join(".system_generated").join("logs").join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&path) else { continue; };
        if !meta.is_file() { continue; }
        let modified_ms = meta.modified().ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64).unwrap_or(0);
        out.push((path, conv_id, meta.len(), modified_ms));
    }
    out
}

fn extract_user_label(content: &str) -> String {
    let inner = if let Some(s) = content.find("<USER_REQUEST>") {
        let after = &content[s + "<USER_REQUEST>".len()..];
        if let Some(e) = after.find("</USER_REQUEST>") {
            &after[..e]
        } else {
            after
        }
    } else {
        content
    };
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in inner.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
        if out.chars().count() >= 56 {
            break;
        }
    }
    out.trim().to_string()
}

fn extract_created_at_ms(line: &str) -> Option<u64> {
    let idx = line.find("\"created_at\"")?;
    let rest = line[idx + 12..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    parse_rfc3339_ms(&rest[..end])
}

fn parse_transcript_file(
    path: &Path,
    conv_id: String,
    file_len: u64,
    modified_ms: u64,
) -> Option<CachedTranscript> {
    let file = File::open(path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let mut label = String::new();
    let mut activity_ts_ms = Vec::new();
    let mut turns = Vec::new();

    for line in reader.lines().map_while(Result::ok) {
        if let Some(ts) = extract_created_at_ms(&line) {
            activity_ts_ms.push(ts);
        }
        if label.is_empty()
            && line.contains("\"USER_INPUT\"")
            && let Ok(v) = serde_json::from_str::<Value>(&line)
            && let Some(c) = v.get("content").and_then(Value::as_str)
        {
            let candidate = extract_user_label(c);
            if !candidate.is_empty() {
                label = candidate;
            }
        }
        if !line.contains("\"input_tokens\"") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let fresh_in = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read = obj.get("cache_read_tokens").and_then(Value::as_u64).unwrap_or(0);
        let out = obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        if fresh_in == 0 && cache_read == 0 && out == 0 {
            continue;
        }
        let raw_model = obj.get("model").and_then(Value::as_str).unwrap_or("unknown").to_string();
        let cost = api_equiv_cost(&raw_model, fresh_in, cache_read, out);
        let ts_ms = obj.get("created_at").and_then(Value::as_str).and_then(parse_rfc3339_ms);
        let is_carbon = {
            let low = raw_model.to_ascii_lowercase();
            low.contains("carbon")
                || low.contains("opus")
                || (low.contains("neon") && (low.contains("xhigh") || low.contains("high")))
        };
        turns.push(ParsedTurn { ts_ms, raw_model, fresh_in, cache_read, out, cost, is_carbon });
    }

    Some(CachedTranscript { conv_id, file_len, modified_ms, label, activity_ts_ms, turns })
}

#[derive(Default)]
struct BucketAcc {
    fresh_in: u64,
    cache_read: u64,
    out: u64,
    turns: u64,
    cost: f64,
    convs: HashSet<String>,
}

impl BucketAcc {
    fn add(&mut self, t: &ParsedTurn, conv_id: Option<&str>) {
        self.fresh_in += t.fresh_in;
        self.cache_read += t.cache_read;
        self.out += t.out;
        self.turns += 1;
        self.cost += t.cost;
        if let Some(cid) = conv_id {
            self.convs.insert(cid.to_string());
        }
    }

    fn finish(&self) -> TokenBurnBucket {
        let tot_prompt = self.fresh_in + self.cache_read;
        let hit = if tot_prompt > 0 {
            (self.cache_read as f64 / tot_prompt as f64) * 100.0
        } else {
            0.0
        };
        TokenBurnBucket {
            convs: self.convs.len(),
            turns: self.turns,
            fresh_in: self.fresh_in,
            cache_read: self.cache_read,
            cache_hit_pct: round1(hit),
            out: self.out,
            api_equiv_usd: round2(self.cost),
        }
    }
}

#[derive(Default)]
struct ConvAcc {
    fresh_in: u64,
    cache_read: u64,
    out: u64,
    turns: u64,
    cost: f64,
    carbon_turns: u64,
    last_24h: bool,
    latest_ts: u64,
    latest_context: u64,
    label: String,
}

#[derive(Default)]
struct Conv10mAcc {
    label: String,
    latest_ts: u64,
    latest_model: String,
    latest_is_carbon: bool,
    latest_context: u64,
    turns: u64,
    fresh_in: u64,
    cache_read: u64,
    weighted_tokens: u64,
    cost: f64,
}

#[derive(Default)]
struct Parent10mGroup {
    self_acc: Option<Conv10mAcc>,
    children: Vec<(String, Conv10mAcc)>,
}

/// Walks `parent_conversation_id` links up to the root ancestor (cycle-safe, max 8 hops).
fn resolve_root_parent_id<'a>(
    conv_id: &str,
    summaries_meta: &'a HashMap<String, SummaryMeta>,
) -> Option<&'a str> {
    let mut cur = conv_id;
    let mut root: Option<&'a str> = None;
    for _ in 0..8 {
        let Some(parent) = summaries_meta
            .get(cur)
            .map(|m| m.parent_conversation_id.trim())
            .filter(|p| !p.is_empty() && *p != cur)
        else {
            break;
        };
        if parent == conv_id {
            break;
        }
        root = Some(parent);
        cur = parent;
    }
    root
}

fn format_subagent_label(conv_id: &str, meta: Option<&SummaryMeta>, fallback_label: &str) -> String {
    if let Some(title) = meta.map(|m| m.title.trim()).filter(|s| !s.is_empty()) {
        return title.to_string();
    }
    if let Some(agent) = meta.map(|m| m.agent_name.trim()).filter(|s| !s.is_empty()) {
        if agent.eq_ignore_ascii_case("self") {
            let short6: String = conv_id.chars().take(6).collect();
            return format!("self ({short6})");
        }
        return agent.to_string();
    }
    if !fallback_label.trim().is_empty() {
        return fallback_label.trim().to_string();
    }
    conv_id.chars().take(12).collect()
}

fn format_running_child_label(conv_id: &str, meta: Option<&SummaryMeta>, tr_label: &str) -> String {
    if let Some(title) = meta.map(|m| m.title.trim()).filter(|s| !s.is_empty()) {
        return title.to_string();
    }
    if !tr_label.trim().is_empty() {
        return tr_label.trim().to_string();
    }
    format_subagent_label(conv_id, meta, "")
}

fn aggregate_snapshot(
    files: &HashMap<PathBuf, CachedTranscript>,
    summaries_meta: &HashMap<String, SummaryMeta>,
    now: u64,
    days: u64,
    carbon_cap: usize,
    active_window_mins: u64,
    authoritative_meta: bool,
) -> TokenBurnSnapshot {
    let win_mins = normalize_active_window_mins(active_window_mins);
    let t_active_win = now.saturating_sub(win_mins * 60_000);
    let t_carbon_alarm = now.saturating_sub(CARBON_ALARM_WINDOW_MINS * 60_000);
    let t_10m_fixed = now.saturating_sub(10 * 60_000);
    let t_5h = now.saturating_sub(5 * MS_PER_HOUR);
    let t_24h = now.saturating_sub(24 * MS_PER_HOUR);
    let t_nd = now.saturating_sub(days * MS_PER_DAY);

    let (mut w_10m, mut w_5h, mut w_24h, mut w_nd, mut w_all) = (
        BucketAcc::default(),
        BucketAcc::default(),
        BucketAcc::default(),
        BucketAcc::default(),
        BucketAcc::default(),
    );
    let mut buckets_10m_2m = [0u64; 5];
    let mut weighted_10m_tokens: u64 = 0;
    let mut by_conv_10m: HashMap<String, Conv10mAcc> = HashMap::new();
    let mut by_model_24h: HashMap<String, BucketAcc> = HashMap::new();
    let (mut carbon_24h_cost, mut carbon_24h_turns) = (0.0f64, 0u64);
    let mut by_conv_nd: HashMap<String, ConvAcc> = HashMap::new();
    let mut active_chats: Vec<ActiveCarbonChat> = Vec::new();
    let mut active_carbon_chats: Vec<ActiveCarbonChat> = Vec::new();
    let mut seen_transcript_ids: HashSet<String> = HashSet::with_capacity(files.len());
    let mut seen_active_ids: HashSet<String> = HashSet::new();
    let mut running_children_by_parent: HashMap<String, (u64, Vec<ActiveChildChat>)> = HashMap::new();

    for tr in files.values() {
        seen_transcript_ids.insert(tr.conv_id.clone());
        let meta = summaries_meta.get(&tr.conv_id);
        let is_child = meta.is_some_and(|m| m.is_child);
        let is_archived = meta.is_some_and(|m| m.archived);
        let is_running = meta.is_some_and(|m| m.is_running);
        let display_label = meta
            .map(|m| m.title.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!tr.label.is_empty()).then(|| tr.label.clone()))
            .unwrap_or_else(|| tr.conv_id.chars().take(12).collect());

        let (mut latest_ts, mut latest_model, mut latest_is_carbon, mut latest_context, mut turns_in_win) =
            (0u64, String::new(), false, 0u64, 0u64);
        let (mut chat_total_turns, mut chat_fresh_in, mut chat_cache_read) = (0u64, 0u64, 0u64);
        let mut last_activity_ms: u64 = 0;
        let mut events_in_win: u64 = 0;
        let mut events_10m_strict: u64 = 0;
        for &ts in &tr.activity_ts_ms {
            if ts > last_activity_ms {
                last_activity_ms = ts;
            }
            if ts >= t_active_win {
                events_in_win += 1;
            }
            if ts >= t_carbon_alarm {
                events_10m_strict += 1;
            }
        }

        for t in &tr.turns {
            w_all.add(t, Some(&tr.conv_id));
            chat_total_turns += 1;
            chat_fresh_in = chat_fresh_in.saturating_add(t.fresh_in);
            chat_cache_read = chat_cache_read.saturating_add(t.cache_read);
            let Some(ts) = t.ts_ms else { continue; };
            if ts > last_activity_ms {
                last_activity_ms = ts;
            }
            if tr.activity_ts_ms.is_empty() {
                if ts >= t_active_win {
                    events_in_win += 1;
                }
                if ts >= t_carbon_alarm {
                    events_10m_strict += 1;
                }
            }
            if ts >= latest_ts {
                latest_ts = ts;
                latest_model = t.raw_model.clone();
                latest_is_carbon = t.is_carbon;
                latest_context = t.fresh_in.saturating_add(t.cache_read);
            }
            if ts >= t_active_win {
                turns_in_win += 1;
            }
            if ts >= t_10m_fixed {
                w_10m.add(t, Some(&tr.conv_id));
                let eff = weighted_effective_tokens_from_cost(t.cost);
                weighted_10m_tokens = weighted_10m_tokens.saturating_add(eff);
                let age_ms = now.saturating_sub(ts);
                let bucket_from_now = (age_ms / BURN_10M_BUCKET_MS).min(4) as usize;
                let idx = 4 - bucket_from_now;
                buckets_10m_2m[idx] = buckets_10m_2m[idx].saturating_add(eff);

                let b = by_conv_10m.entry(tr.conv_id.clone()).or_default();
                if b.label.is_empty() {
                    b.label = display_label.clone();
                }
                if ts >= b.latest_ts {
                    b.latest_ts = ts;
                    b.latest_model = t.raw_model.clone();
                    b.latest_is_carbon = t.is_carbon;
                    b.latest_context = t.fresh_in.saturating_add(t.cache_read);
                }
                b.turns += 1;
                b.fresh_in += t.fresh_in;
                b.cache_read += t.cache_read;
                b.weighted_tokens = b.weighted_tokens.saturating_add(eff);
                b.cost += t.cost;
            }
            if ts >= t_nd {
                w_nd.add(t, Some(&tr.conv_id));
                let c = by_conv_nd.entry(tr.conv_id.clone()).or_default();
                c.fresh_in += t.fresh_in;
                c.cache_read += t.cache_read;
                c.out += t.out;
                c.turns += 1;
                c.cost += t.cost;
                if t.is_carbon { c.carbon_turns += 1; }
                if c.label.is_empty() { c.label = display_label.clone(); }
                if ts >= t_24h { c.last_24h = true; }
                if ts >= c.latest_ts {
                    c.latest_ts = ts;
                    c.latest_context = t.fresh_in.saturating_add(t.cache_read);
                }
            }
            if ts >= t_24h {
                w_24h.add(t, Some(&tr.conv_id));
                by_model_24h.entry(human_model_name(&t.raw_model)).or_default().add(t, Some(&tr.conv_id));
                if t.is_carbon {
                    carbon_24h_cost += t.cost;
                    carbon_24h_turns += 1;
                }
            }
            if ts >= t_5h { w_5h.add(t, Some(&tr.conv_id)); }
        }

        if is_child && !is_archived && is_running
            && let Some(root_id) = resolve_root_parent_id(&tr.conv_id, summaries_meta)
        {
            let child_ts = last_activity_ms.max(
                meta.and_then(|m| m.last_modified_ms)
                    .filter(|&ms| ms > 0)
                    .map(|ms| ms as u64)
                    .unwrap_or(0),
            );
            let child_age = if child_ts > 0 { now.saturating_sub(child_ts) / 1000 } else { 0 };
            let entry = running_children_by_parent.entry(root_id.to_string()).or_default();
            if child_ts > entry.0 {
                entry.0 = child_ts;
            }
            entry.1.push(ActiveChildChat {
                conversation_id: tr.conv_id.clone(),
                agent_name: meta.map(|m| m.agent_name.clone()).unwrap_or_default(),
                label: format_running_child_label(&tr.conv_id, meta, &tr.label),
                model: if latest_model.is_empty() {
                    "Pending".to_string()
                } else {
                    human_model_name(&latest_model)
                },
                is_carbon: latest_is_carbon,
                is_running: true,
                last_turn_age_secs: child_age,
            });
        }

        let is_deleted = authoritative_meta && meta.is_none();
        let eligible = !is_child && !is_archived && !is_deleted;
        let in_active_view = eligible && (is_running || (last_activity_ms >= t_active_win && events_in_win > 0));
        let in_carbon_alarm = eligible && latest_is_carbon && (is_running || (last_activity_ms >= t_carbon_alarm && events_10m_strict > 0));
        if in_active_view || in_carbon_alarm {
            let avg_context = chat_fresh_in
                .saturating_add(chat_cache_read)
                .checked_div(chat_total_turns)
                .unwrap_or(0);
            let cache_hit_pct = compute_cache_hit_pct(chat_fresh_in, chat_cache_read);
            let fresh_per_turn = chat_fresh_in.checked_div(chat_total_turns).unwrap_or(0);
            let is_high_tier = is_high_tier_model(&latest_model, latest_is_carbon);
            let is_bloated = latest_context >= BLOAT_LATEST_CONTEXT_THRESHOLD;
            let is_cold_cache = is_high_tier
                && chat_total_turns >= 3
                && (cache_hit_pct < COLD_CACHE_HIT_THRESHOLD_PCT
                    || fresh_per_turn >= COLD_CACHE_FRESH_PER_TURN_THRESHOLD);
            let entry = ActiveCarbonChat {
                conversation_id: tr.conv_id.clone(),
                project_id: meta.map(|m| m.project_id.clone()).unwrap_or_default(),
                project_name: String::new(),
                spine_hex: String::new(),
                label: display_label,
                model: if latest_model.is_empty() { "Pending".to_string() } else { human_model_name(&latest_model) },
                turns_10m: turns_in_win,
                last_turn_age_secs: if last_activity_ms > 0 { now.saturating_sub(last_activity_ms) / 1000 } else { 0 },
                events_10m: events_in_win,
                is_carbon: latest_is_carbon,
                is_running,
                recently_renamed: false,
                prev_label: String::new(),
                total_turns: chat_total_turns,
                avg_context,
                cache_hit_pct,
                fresh_per_turn,
                is_high_tier,
                is_bloated,
                is_cold_cache,
                is_unread: false,
                marked_as_unread: false,
                is_waiting: false,
                last_user_view_time_ms: None,
                running_child_count: 0,
                running_children: Vec::new(),
            };
            if in_carbon_alarm {
                active_carbon_chats.push(entry.clone());
            }
            if in_active_view {
                seen_active_ids.insert(entry.conversation_id.clone());
                active_chats.push(entry);
            }
        }
    }

    // Also pick up brand-new running children present in conversation_summaries.db before their transcript.jsonl exists.
    for (cid, meta) in summaries_meta {
        if seen_transcript_ids.contains(cid) || !meta.is_child || meta.archived || !meta.is_running {
            continue;
        }
        let Some(root_id) = resolve_root_parent_id(cid, summaries_meta) else {
            continue;
        };
        let child_ts = meta
            .last_modified_ms
            .filter(|&ms| ms > 0)
            .map(|ms| ms as u64)
            .unwrap_or(0);
        let child_age = if child_ts > 0 { now.saturating_sub(child_ts) / 1000 } else { 0 };
        let entry = running_children_by_parent.entry(root_id.to_string()).or_default();
        if child_ts > entry.0 {
            entry.0 = child_ts;
        }
        entry.1.push(ActiveChildChat {
            conversation_id: cid.clone(),
            agent_name: meta.agent_name.clone(),
            label: format_running_child_label(cid, Some(meta), ""),
            model: "Pending".to_string(),
            is_carbon: false,
            is_running: true,
            last_turn_age_secs: child_age,
        });
    }

    // Sort & cap each parent's running children, then attach onto existing active_chats rows or synthesize missing parent rows.
    for (root_id, (max_child_ts, mut children)) in running_children_by_parent {
        if children.is_empty() {
            continue;
        }
        children.sort_by(|a, b| {
            a.last_turn_age_secs
                .cmp(&b.last_turn_age_secs)
                .then_with(|| a.conversation_id.cmp(&b.conversation_id))
        });
        let count = children.len();
        children.truncate(MAX_RUNNING_CHILDREN_PER_PARENT);
        if let Some(parent_row) = active_chats.iter_mut().find(|c| c.conversation_id == root_id) {
            parent_row.is_running = true;
            if max_child_ts > 0 {
                let child_age = now.saturating_sub(max_child_ts) / 1000;
                if child_age < parent_row.last_turn_age_secs {
                    parent_row.last_turn_age_secs = child_age;
                }
            }
            parent_row.running_child_count = count;
            parent_row.running_children = children;
        } else if !seen_active_ids.contains(&root_id) {
            let pmeta = summaries_meta.get(&root_id);
            if pmeta.is_some_and(|m| m.is_child || m.archived) {
                continue;
            }
            if authoritative_meta && pmeta.is_none() {
                continue;
            }
            let p_label = pmeta
                .map(|m| m.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| root_id.chars().take(12).collect());
            let p_ts = max_child_ts.max(
                pmeta
                    .and_then(|m| m.last_modified_ms)
                    .filter(|&ms| ms > 0)
                    .map(|ms| ms as u64)
                    .unwrap_or(0),
            );
            seen_active_ids.insert(root_id.clone());
            active_chats.push(ActiveCarbonChat {
                conversation_id: root_id,
                project_id: pmeta.map(|m| m.project_id.clone()).unwrap_or_default(),
                project_name: String::new(),
                spine_hex: String::new(),
                label: p_label,
                model: "Pending".to_string(),
                turns_10m: 0,
                last_turn_age_secs: if p_ts > 0 { now.saturating_sub(p_ts) / 1000 } else { 0 },
                events_10m: 0,
                is_carbon: false,
                is_running: true,
                recently_renamed: false,
                prev_label: String::new(),
                total_turns: 0,
                avg_context: 0,
                cache_hit_pct: 0.0,
                fresh_per_turn: 0,
                is_high_tier: false,
                is_bloated: false,
                is_cold_cache: false,
                is_unread: false,
                marked_as_unread: false,
                is_waiting: false,
                last_user_view_time_ms: None,
                running_child_count: count,
                running_children: children,
            });
        }
    }

    active_chats.sort_by_key(|c| (!c.is_running, c.last_turn_age_secs));
    active_carbon_chats.sort_by_key(|c| (!c.is_running, c.last_turn_age_secs));
    let active_chats_10m = active_chats.len();
    let active_carbon_count = active_carbon_chats.len();

    let total_24h_cost = if w_24h.cost > 0.0 { w_24h.cost } else { 1e-9 };
    let carbon_share_pct = if w_24h.turns > 0 {
        (carbon_24h_cost / total_24h_cost) * 100.0
    } else {
        0.0
    };

    let (status, label) = if active_carbon_count > carbon_cap {
        ("RED_CARBON_ALARM", "🔴 CARBON ALARM")
    } else if active_carbon_count == carbon_cap {
        ("YELLOW_CARBON_FULL", "🟡 SLOTS FULL")
    } else {
        ("GREEN_OK", "🟢 CARBON OK")
    };

    let mut models_24h: Vec<TokenBurnModelRow> = by_model_24h
        .into_iter()
        .map(|(model, acc)| TokenBurnModelRow {
            model,
            turns: acc.turns,
            fresh_in: acc.fresh_in,
            cache_read: acc.cache_read,
            out: acc.out,
            weight_pct: round1((acc.cost / total_24h_cost) * 100.0),
            api_equiv_usd: round2(acc.cost),
        })
        .collect();
    models_24h.sort_by(|a, b| b.api_equiv_usd.partial_cmp(&a.api_equiv_usd).unwrap_or(std::cmp::Ordering::Equal));

    let mut top_conversations: Vec<TokenBurnConvRow> = Vec::with_capacity(by_conv_nd.len());
    let mut compact_candidates: Vec<TokenBurnConvRow> = Vec::new();
    for (cid, c) in by_conv_nd {
        let avg_ctx = (c.fresh_in + c.cache_read) / c.turns.max(1);
        let fallback: String = cid.chars().take(12).collect();
        let row = TokenBurnConvRow {
            conversation_id: cid,
            label: if c.label.is_empty() { fallback } else { c.label },
            turns: c.turns,
            carbon_turns: c.carbon_turns,
            avg_context: avg_ctx,
            fresh_in: c.fresh_in,
            cache_read: c.cache_read,
            out: c.out,
            api_equiv_usd: round2(c.cost),
        };
        if c.last_24h && c.latest_context >= BLOAT_LATEST_CONTEXT_THRESHOLD { compact_candidates.push(row.clone()); }
        top_conversations.push(row);
    }

    top_conversations.sort_by(|a, b| b.api_equiv_usd.partial_cmp(&a.api_equiv_usd).unwrap_or(std::cmp::Ordering::Equal));
    top_conversations.truncate(TOP_CONVS_LIMIT);
    compact_candidates.sort_by(|a, b| b.api_equiv_usd.partial_cmp(&a.api_equiv_usd).unwrap_or(std::cmp::Ordering::Equal));
    compact_candidates.truncate(COMPACT_CANDIDATES_LIMIT);

    let total_10m_f = weighted_10m_tokens.max(1) as f64;
    let mut grouped_10m: HashMap<String, Parent10mGroup> = HashMap::new();
    for (cid, acc) in by_conv_10m {
        if let Some(root_id) = resolve_root_parent_id(&cid, summaries_meta) {
            grouped_10m
                .entry(root_id.to_string())
                .or_default()
                .children
                .push((cid, acc));
        } else {
            grouped_10m.entry(cid).or_default().self_acc = Some(acc);
        }
    }

    let mut top_burners_10m: Vec<Burn10mBurnerDto> = grouped_10m
        .into_iter()
        .map(|(root_id, mut group)| {
            group.children.sort_by(|(a_id, a), (b_id, b)| {
                b.weighted_tokens
                    .cmp(&a.weighted_tokens)
                    .then_with(|| a_id.cmp(b_id))
            });

            let subagent_count = group.children.len();
            let mut total_turns: u64 = 0;
            let mut total_fresh_in: u64 = 0;
            let mut total_cache_read: u64 = 0;
            let mut total_weighted: u64 = 0;
            let mut total_cost: f64 = 0.0;

            if let Some(ref s) = group.self_acc {
                total_turns = total_turns.saturating_add(s.turns);
                total_fresh_in = total_fresh_in.saturating_add(s.fresh_in);
                total_cache_read = total_cache_read.saturating_add(s.cache_read);
                total_weighted = total_weighted.saturating_add(s.weighted_tokens);
                total_cost += s.cost;
            }

            let mut top_child_model = String::new();
            let mut top_child_is_carbon = false;
            let mut subagents: Vec<Burn10mChildDto> =
                Vec::with_capacity(subagent_count.min(BURN_10M_MAX_SUBAGENTS_PER_PARENT));

            for (idx, (child_id, ch)) in group.children.into_iter().enumerate() {
                total_turns = total_turns.saturating_add(ch.turns);
                total_fresh_in = total_fresh_in.saturating_add(ch.fresh_in);
                total_cache_read = total_cache_read.saturating_add(ch.cache_read);
                total_weighted = total_weighted.saturating_add(ch.weighted_tokens);
                total_cost += ch.cost;

                if idx == 0 {
                    top_child_model = ch.latest_model.clone();
                    top_child_is_carbon = ch.latest_is_carbon;
                }
                if idx < BURN_10M_MAX_SUBAGENTS_PER_PARENT {
                    let cmeta = summaries_meta.get(&child_id);
                    let agent_name = cmeta.map(|m| m.agent_name.clone()).unwrap_or_default();
                    let label = format_subagent_label(&child_id, cmeta, &ch.label);
                    let avg_context = ch.fresh_in.saturating_add(ch.cache_read) / ch.turns.max(1);
                    subagents.push(Burn10mChildDto {
                        conversation_id: child_id,
                        label,
                        agent_name,
                        model: if ch.latest_model.is_empty() {
                            "Unknown".to_string()
                        } else {
                            human_model_name(&ch.latest_model)
                        },
                        is_carbon: ch.latest_is_carbon,
                        turns: ch.turns,
                        weighted_tokens: ch.weighted_tokens,
                        share_pct: round1((ch.weighted_tokens as f64 / total_10m_f) * 100.0),
                        avg_context,
                        api_equiv_usd: round2(ch.cost),
                    });
                }
            }

            let fallback: String = root_id.chars().take(12).collect();
            let label = group
                .self_acc
                .as_ref()
                .map(|s| s.label.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    summaries_meta
                        .get(&root_id)
                        .map(|m| m.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or(fallback);

            let (raw_model, is_carbon) = match &group.self_acc {
                Some(s) if !s.latest_model.is_empty() => (s.latest_model.as_str(), s.latest_is_carbon),
                _ => (top_child_model.as_str(), top_child_is_carbon),
            };

            let avg_context = total_fresh_in.saturating_add(total_cache_read) / total_turns.max(1);
            let (cache_hit_pct, fresh_per_turn, is_high_tier, is_bloated, is_cold_cache) =
                if let Some(ref s) = group.self_acc {
                    let hit = compute_cache_hit_pct(s.fresh_in, s.cache_read);
                    let fpt = s.fresh_in / s.turns.max(1);
                    let hi = is_high_tier_model(&s.latest_model, s.latest_is_carbon);
                    let bloat = s.latest_context >= BLOAT_LATEST_CONTEXT_THRESHOLD;
                    let cold = hi
                        && s.turns >= 2
                        && (hit < COLD_CACHE_HIT_THRESHOLD_PCT
                            || fpt >= COLD_CACHE_FRESH_PER_TURN_THRESHOLD);
                    (hit, fpt, hi, bloat, cold)
                } else {
                    let hit = compute_cache_hit_pct(total_fresh_in, total_cache_read);
                    let fpt = total_fresh_in / total_turns.max(1);
                    let hi = is_high_tier_model(raw_model, is_carbon);
                    (hit, fpt, hi, false, false)
                };

            Burn10mBurnerDto {
                conversation_id: root_id,
                label,
                model: if raw_model.is_empty() {
                    "Unknown".to_string()
                } else {
                    human_model_name(raw_model)
                },
                is_carbon,
                turns: total_turns,
                weighted_tokens: total_weighted,
                share_pct: round1((total_weighted as f64 / total_10m_f) * 100.0),
                avg_context,
                api_equiv_usd: round2(total_cost),
                cache_hit_pct,
                fresh_per_turn,
                is_high_tier,
                is_bloated,
                is_cold_cache,
                subagent_count,
                subagents,
            }
        })
        .collect();
    top_burners_10m.sort_by(|a, b| {
        b.weighted_tokens
            .cmp(&a.weighted_tokens)
            .then_with(|| a.conversation_id.cmp(&b.conversation_id))
    });
    top_burners_10m.truncate(BURN_10M_TOP_BURNERS);

    TokenBurnSnapshot {
        generated_at_ms: now,
        scan_elapsed_ms: 0,
        transcript_files: files.len(),
        days_window: days,
        guardrail: TokenBurnGuardrail {
            status: status.to_string(),
            label: label.to_string(),
            active_carbon_count,
            carbon_chat_cap: carbon_cap,
            active_chats_10m,
            active_window_mins: win_mins,
            carbon_24h_weight_pct: round1(carbon_share_pct),
            carbon_24h_turns,
            total_24h_turns: w_24h.turns,
        },
        active_chats,
        active_carbon_chats,
        win_10m: w_10m.finish(),
        weighted_10m_tokens,
        buckets_10m_2m,
        top_burners_10m,
        win_5h: w_5h.finish(),
        win_24h: w_24h.finish(),
        win_7d: w_nd.finish(),
        win_all: w_all.finish(),
        models_24h,
        top_conversations,
        compact_candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_chat(root: &Path, cid: &str, lines: &str) {
        let log_dir = root.join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(log_dir.join("transcript.jsonl"), lines).unwrap();
    }

    #[test]
    fn cost_and_model_family_match_python_rates() {
        assert_eq!(human_model_name("Gemini Carbon (High)"), "Gemini 4 Carbon (High)");
        assert_eq!(human_model_name("Gemini Neon (Medium)"), "Gemini 4 Neon (Medium)");
        assert_eq!(human_model_name("Gemini Hydrogen (Low)"), "Gemini 4 Hydrogen (Low)");
        let c = api_equiv_cost("Gemini Carbon (High)", 1_000_000, 1_000_000, 1_000_000);
        assert!((c - 24.40).abs() < 1e-6);
    }

    #[test]
    fn carbon_slot_alarm_tracks_10m_active_latest_model_and_excludes_archived_or_downgraded() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_slots_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        write_chat(&tmp, "c1", "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Coord 1</USER_REQUEST>\"}\n{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:58:00Z\"}\n");
        write_chat(&tmp, "c2", "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Coord 2</USER_REQUEST>\"}\n{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:55:00Z\"}\n");
        write_chat(&tmp, "c3", "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Stray 3</USER_REQUEST>\"}\n{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:52:00Z\"}\n");
        write_chat(&tmp, "c4", "{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:56:00Z\"}\n{\"model\":\"gemini-4-neon-medium\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:59:00Z\"}\n");
        write_chat(&tmp, "c5", "{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":5000,\"cache_read_tokens\":10000,\"output_tokens\":500,\"created_at\":\"2026-12-21T19:45:00Z\"}\n");

        let cache = TokenBurnCache::new();
        let (snap1, changed1) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 10, false);
        assert!(changed1);
        assert_eq!(snap1.guardrail.status, "RED_CARBON_ALARM");
        assert_eq!((snap1.guardrail.active_carbon_count, snap1.guardrail.carbon_chat_cap, snap1.guardrail.active_chats_10m), (3, 2, 4));

        let mut meta2 = HashMap::new();
        meta2.insert("c3".to_string(), SummaryMeta { title: "Stray 3".to_string(), archived: true, ..SummaryMeta::default() });
        let (snap2, changed2) = cache.refresh_from_dir(&tmp, &meta2, now, 2, 10, false);
        assert!(changed2);
        assert_eq!(snap2.guardrail.status, "YELLOW_CARBON_FULL");
        assert_eq!(snap2.guardrail.active_carbon_count, 2);

        meta2.insert("c2".to_string(), SummaryMeta { title: "Subagent".to_string(), is_child: true, ..SummaryMeta::default() });
        let (snap3, _) = cache.refresh_from_dir(&tmp, &meta2, now, 2, 10, false);
        assert_eq!(snap3.guardrail.status, "GREEN_OK");
        assert_eq!(snap3.guardrail.active_carbon_count, 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn active_chats_tracks_all_events_running_state_and_authoritative_deletes() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_act_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        write_chat(&tmp, "neon_u", "{\"model\":\"gemini-4-neon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:40:00Z\"}\n{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Ping</USER_REQUEST>\",\"created_at\":\"2026-12-21T19:59:00Z\"}\n");
        write_chat(&tmp, "carb_t", "{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:45:00Z\"}\n{\"type\":\"GENERIC\",\"created_at\":\"2026-12-21T19:59:30Z\"}\n");
        write_chat(&tmp, "run_old", "{\"model\":\"gemini-4-neon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:30:00Z\"}\n");
        write_chat(&tmp, "deleted_c", "{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:58:00Z\"}\n");

        let mut meta = HashMap::new();
        meta.insert("neon_u".to_string(), SummaryMeta { title: "Neon Ping".to_string(), ..SummaryMeta::default() });
        meta.insert("carb_t".to_string(), SummaryMeta { title: "Carb Tool".to_string(), ..SummaryMeta::default() });
        meta.insert("run_old".to_string(), SummaryMeta { title: "Still Spinning".to_string(), is_running: true, ..SummaryMeta::default() });

        let (snap, _) = TokenBurnCache::new().refresh_from_dir(&tmp, &meta, now, 2, 10, true);
        assert_eq!(snap.guardrail.active_chats_10m, 3);
        assert_eq!(snap.guardrail.active_carbon_count, 1);
        let neon = snap.active_chats.iter().find(|c| c.conversation_id == "neon_u").unwrap();
        assert!(!neon.is_carbon && neon.turns_10m == 0 && neon.events_10m == 1);
        let carb = snap.active_carbon_chats.iter().find(|c| c.conversation_id == "carb_t").unwrap();
        assert!(carb.is_carbon && carb.events_10m == 1);
        assert_eq!(snap.active_chats[0].conversation_id, "run_old");
        assert!(snap.active_chats[0].is_running);
        assert!(!snap.active_chats.iter().any(|c| c.conversation_id == "deleted_c"));
        let dto = HudTokenBurnDto::from(&snap);
        assert!(dto.active_chat_names.iter().any(|n| n == "[C] Carb Tool"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn active_window_presets_expand_chat_list_without_false_carbon_alarm() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_win_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        write_chat(&tmp, "c_5m", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:55:00Z\"}\n");
        write_chat(&tmp, "c_30m", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:30:00Z\"}\n");
        write_chat(&tmp, "c_3h", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T17:00:00Z\"}\n");
        write_chat(&tmp, "c_6h", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T14:00:00Z\"}\n");

        let cache = TokenBurnCache::new();
        let (s10, _) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 10, false);
        assert_eq!(s10.guardrail.active_window_mins, 10);
        assert_eq!(s10.guardrail.active_chats_10m, 1);
        assert_eq!(s10.guardrail.active_carbon_count, 1);
        assert_eq!(s10.guardrail.status, "GREEN_OK");

        let (s60, changed60) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 60, false);
        assert!(changed60);
        assert_eq!(s60.guardrail.active_window_mins, 60);
        assert_eq!(s60.guardrail.active_chats_10m, 2);
        assert_eq!(s60.guardrail.active_carbon_count, 1);
        assert_eq!(s60.guardrail.status, "GREEN_OK");

        let (s240, changed240) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 240, false);
        assert!(changed240);
        assert_eq!(s240.guardrail.active_window_mins, 240);
        assert_eq!(s240.guardrail.active_chats_10m, 3);
        assert_eq!(s240.guardrail.active_carbon_count, 1);
        assert_eq!(s240.guardrail.status, "GREEN_OK");

        let (s_invalid, _) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 42, false);
        assert_eq!(s_invalid.guardrail.active_window_mins, 10);
        assert_eq!(s_invalid.guardrail.active_chats_10m, 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fixed_10m_weighted_buckets_and_top_burners_stay_stable_across_window_presets() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_10m_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        // 9m ago (bucket 0) on Helium: 1000 fresh + 0 cache + 200 out -> 2000 eff
        write_chat(&tmp, "b_old", "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Old Helium</USER_REQUEST>\"}\n{\"model\":\"gemini-helium-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":200,\"created_at\":\"2026-12-21T19:51:00Z\"}\n");
        // 1m ago (bucket 4) on Carbon subagent: 3000 fresh + 3000 cache + 600 out -> $0.0252 -> 8400 eff
        write_chat(&tmp, "b_sub_carb", "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Carbon Sub</USER_REQUEST>\"}\n{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":3000,\"cache_read_tokens\":3000,\"output_tokens\":600,\"created_at\":\"2026-12-21T19:59:00Z\"}\n");
        // 20m ago (outside fixed 10m window): must NOT enter 10m burn even when active_window_mins=60
        write_chat(&tmp, "b_outside", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":90000,\"cache_read_tokens\":0,\"output_tokens\":9000,\"created_at\":\"2026-12-21T19:40:00Z\"}\n");

        let mut meta = HashMap::new();
        meta.insert(
            "b_sub_carb".to_string(),
            SummaryMeta {
                title: "Carbon Sub".to_string(),
                is_child: true,
                ..SummaryMeta::default()
            },
        );

        let cache = TokenBurnCache::new();
        let (s10, _) = cache.refresh_from_dir(&tmp, &meta, now, 2, 10, false);
        let (s60, _) = cache.refresh_from_dir(&tmp, &meta, now, 2, 60, false);

        assert_eq!(s10.weighted_10m_tokens, 10_400);
        assert_eq!(s10.buckets_10m_2m, [2_000, 0, 0, 0, 8_400]);
        assert_eq!(s60.weighted_10m_tokens, s10.weighted_10m_tokens);
        assert_eq!(s60.buckets_10m_2m, s10.buckets_10m_2m);
        assert_eq!(s10.top_burners_10m.len(), 2);
        assert_eq!(s10.top_burners_10m[0].conversation_id, "b_sub_carb");
        assert!(s10.top_burners_10m[0].is_carbon);
        assert!(s10.top_burners_10m[0].share_pct > 80.0);
        let dto = HudTokenBurnDto::from(&s10);
        assert_eq!(dto.weighted_10m_tokens, 10_400);
        assert_eq!(dto.buckets_10m_2m, [2_000, 0, 0, 0, 8_400]);
        assert_eq!(dto.top_burners_10m.len(), 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn flags_context_bloat_and_cold_cache_accurately() {
        let now = 1_700_000_000_000u64;
        let mut files = HashMap::new();
        let cold_turns: Vec<ParsedTurn> = (0..3)
            .map(|i| ParsedTurn {
                ts_ms: Some(now - (3 - i) * 30_000),
                raw_model: "gemini-helium-high".into(),
                fresh_in: 40_000,
                cache_read: 160_000,
                out: 800,
                cost: 0.15,
                is_carbon: false,
            })
            .collect();
        files.insert(
            PathBuf::from("cold.jsonl"),
            CachedTranscript {
                modified_ms: now,
                file_len: 100,
                conv_id: "conv_cold".into(),
                label: "Cold High".into(),
                turns: cold_turns,
                activity_ts_ms: vec![now - 10_000],
            },
        );
        let med_turns: Vec<ParsedTurn> = (0..3)
            .map(|i| ParsedTurn {
                ts_ms: Some(now - (3 - i) * 30_000),
                raw_model: "gemini-4-neon-medium".into(),
                fresh_in: 20_000,
                cache_read: 60_000,
                out: 500,
                cost: 0.08,
                is_carbon: false,
            })
            .collect();
        files.insert(
            PathBuf::from("med.jsonl"),
            CachedTranscript {
                modified_ms: now,
                file_len: 100,
                conv_id: "conv_med".into(),
                label: "Med Neon".into(),
                turns: med_turns,
                activity_ts_ms: vec![now - 10_000],
            },
        );

        let snap = aggregate_snapshot(&files, &HashMap::new(), now, 7, 2, 10, false);
        let cold = snap.active_chats.iter().find(|c| c.conversation_id == "conv_cold").unwrap();
        assert!(cold.is_high_tier);
        assert!(cold.is_cold_cache);
        assert!(cold.is_bloated);
        assert!((cold.cache_hit_pct - 80.0).abs() < 0.1);

        let med = snap.active_chats.iter().find(|c| c.conversation_id == "conv_med").unwrap();
        assert!(!med.is_high_tier);
        assert!(!med.is_cold_cache);
        assert!(!med.is_bloated);

        let cold_burner = snap.top_burners_10m.iter().find(|b| b.conversation_id == "conv_cold").unwrap();
        assert!(cold_burner.is_cold_cache);
        assert!(cold_burner.is_bloated);
    }

    #[test]
    fn bloat_flag_clears_after_compact_and_ignores_turn_count() {
        let now = 1_700_000_000_000u64;
        let mut files = HashMap::new();

        // 1) Chat had 60 heavy turns (220K ctx), then compacted down to 45K on the latest turn
        let mut compacted_turns: Vec<ParsedTurn> = (0..60)
            .map(|i| ParsedTurn {
                ts_ms: Some(now - (61 - i) * 5_000),
                raw_model: "gemini-4-neon-medium".into(),
                fresh_in: 10_000,
                cache_read: 210_000,
                out: 400,
                cost: 0.05,
                is_carbon: false,
            })
            .collect();
        compacted_turns.push(ParsedTurn {
            ts_ms: Some(now - 2_000),
            raw_model: "gemini-4-neon-medium".into(),
            fresh_in: 45_000,
            cache_read: 0,
            out: 400,
            cost: 0.05,
            is_carbon: false,
        });
        files.insert(
            PathBuf::from("compacted.jsonl"),
            CachedTranscript {
                modified_ms: now,
                file_len: 100,
                conv_id: "conv_compacted".into(),
                label: "Post Compact".into(),
                turns: compacted_turns,
                activity_ts_ms: vec![now - 2_000],
            },
        );

        // 2) Chat has 50 turns, all at 90K ctx (high step count, small prompt) -> NOT bloated
        let many_small_turns: Vec<ParsedTurn> = (0..50)
            .map(|i| ParsedTurn {
                ts_ms: Some(now - (50 - i) * 5_000),
                raw_model: "gemini-4-neon-medium".into(),
                fresh_in: 5_000,
                cache_read: 85_000,
                out: 300,
                cost: 0.03,
                is_carbon: false,
            })
            .collect();
        files.insert(
            PathBuf::from("small.jsonl"),
            CachedTranscript {
                modified_ms: now,
                file_len: 100,
                conv_id: "conv_many_small".into(),
                label: "Many Small".into(),
                turns: many_small_turns,
                activity_ts_ms: vec![now - 5_000],
            },
        );

        // 3) Chat has only 2 turns, latest at 185K ctx -> bloated
        let heavy_turns = vec![
            ParsedTurn {
                ts_ms: Some(now - 20_000),
                raw_model: "gemini-4-neon-medium".into(),
                fresh_in: 100_000,
                cache_read: 0,
                out: 400,
                cost: 0.1,
                is_carbon: false,
            },
            ParsedTurn {
                ts_ms: Some(now - 5_000),
                raw_model: "gemini-4-neon-medium".into(),
                fresh_in: 5_000,
                cache_read: 180_000,
                out: 400,
                cost: 0.1,
                is_carbon: false,
            },
        ];
        files.insert(
            PathBuf::from("heavy.jsonl"),
            CachedTranscript {
                modified_ms: now,
                file_len: 100,
                conv_id: "conv_heavy".into(),
                label: "Heavy Latest".into(),
                turns: heavy_turns,
                activity_ts_ms: vec![now - 5_000],
            },
        );

        let snap = aggregate_snapshot(&files, &HashMap::new(), now, 7, 2, 10, false);

        let compacted = snap.active_chats.iter().find(|c| c.conversation_id == "conv_compacted").unwrap();
        assert!(!compacted.is_bloated);
        let compacted_b = snap.top_burners_10m.iter().find(|b| b.conversation_id == "conv_compacted").unwrap();
        assert!(!compacted_b.is_bloated);

        let small = snap.active_chats.iter().find(|c| c.conversation_id == "conv_many_small").unwrap();
        assert!(!small.is_bloated);

        let heavy = snap.active_chats.iter().find(|c| c.conversation_id == "conv_heavy").unwrap();
        assert!(heavy.is_bloated);
        let heavy_b = snap.top_burners_10m.iter().find(|b| b.conversation_id == "conv_heavy").unwrap();
        assert!(heavy_b.is_bloated);

        assert_eq!(snap.compact_candidates.len(), 1);
        assert_eq!(snap.compact_candidates[0].conversation_id, "conv_heavy");
    }

    #[test]
    fn nests_dispatched_subagents_under_root_parent_in_10m_burners() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_sub_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        // Parent had 0 turns in 10m, only two dispatched subagents burned tokens
        write_chat(&tmp, "325442f4-8e92", "{\"model\":\"gemini-helium-high\",\"input_tokens\":6000,\"cache_read_tokens\":0,\"output_tokens\":600,\"created_at\":\"2026-12-21T19:58:00Z\"}\n");
        write_chat(&tmp, "b7f0be36-8b6a", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":3000,\"cache_read_tokens\":0,\"output_tokens\":300,\"created_at\":\"2026-12-21T19:59:00Z\"}\n");
        // Grandchild under 325442f4-8e92 should also roll up to the root parent
        write_chat(&tmp, "c9999999-1111", "{\"model\":\"gemini-4-neon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:59:30Z\"}\n");

        let mut meta = HashMap::new();
        meta.insert(
            "9b38ba6d-parent".to_string(),
            SummaryMeta {
                title: "vector-core lib.rs".to_string(),
                ..SummaryMeta::default()
            },
        );
        meta.insert(
            "325442f4-8e92".to_string(),
            SummaryMeta {
                parent_conversation_id: "9b38ba6d-parent".to_string(),
                agent_name: "self".to_string(),
                is_child: true,
                ..SummaryMeta::default()
            },
        );
        meta.insert(
            "b7f0be36-8b6a".to_string(),
            SummaryMeta {
                parent_conversation_id: "9b38ba6d-parent".to_string(),
                agent_name: "rust-systems-auditor".to_string(),
                is_child: true,
                ..SummaryMeta::default()
            },
        );
        meta.insert(
            "c9999999-1111".to_string(),
            SummaryMeta {
                parent_conversation_id: "325442f4-8e92".to_string(),
                agent_name: "browser".to_string(),
                is_child: true,
                ..SummaryMeta::default()
            },
        );

        let (snap, _) = TokenBurnCache::new().refresh_from_dir(&tmp, &meta, now, 2, 10, false);
        assert_eq!(snap.top_burners_10m.len(), 1);
        let parent = &snap.top_burners_10m[0];
        assert_eq!(parent.conversation_id, "9b38ba6d-parent");
        assert_eq!(parent.label, "vector-core lib.rs");
        assert_eq!(parent.turns, 3);
        assert_eq!(parent.subagent_count, 3);
        assert_eq!(parent.subagents.len(), 3);
        assert_eq!(parent.subagents[0].label, "self (325442)");
        assert_eq!(parent.subagents[1].label, "rust-systems-auditor");
        assert_eq!(parent.subagents[2].label, "browser");
        assert!((parent.share_pct - 100.0).abs() < 0.2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extracts_workflow_parent_uuid_and_ignores_self_uuid_in_raw_summary() {
        let parent_id = "d42b80e2-1056-4dcf-a775-a2a11ad32d66";
        let child_id = "7af74bce-9930-41ce-87cc-c86aed7fca84";
        let mut wf_blob = Vec::new();
        wf_blob.extend_from_slice(b"prefix");
        wf_blob.extend_from_slice(&[0x32, 0x24]); // field 6: 2$<parent_uuid>
        wf_blob.extend_from_slice(parent_id.as_bytes());
        wf_blob.extend_from_slice(b"suffix");
        assert_eq!(
            extract_parent_uuid_from_raw_summary(child_id, &wf_blob).as_deref(),
            Some(parent_id)
        );

        let mut direct_blob = wf_blob.clone();
        let direct_parent = "11111111-2222-3333-4444-555555555555";
        direct_blob.extend_from_slice(&[0x2a, 0x24]); // field 5: *$<direct_parent>
        direct_blob.extend_from_slice(direct_parent.as_bytes());
        assert_eq!(
            extract_parent_uuid_from_raw_summary(child_id, &direct_blob).as_deref(),
            Some(direct_parent)
        );

        let mut top_blob = Vec::new();
        top_blob.extend_from_slice(&[0x32, 0x24]);
        top_blob.extend_from_slice(parent_id.as_bytes());
        assert_eq!(extract_parent_uuid_from_raw_summary(parent_id, &top_blob), None);
    }

    #[test]
    fn folds_twenty_running_workflow_children_into_parent_and_clears_when_idle() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_fold_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-29T17:35:00Z").unwrap();
        let parent_id = "d42b80e2-1056-4dcf-a775-a2a11ad32d66";

        write_chat(
            &tmp,
            parent_id,
            "{\"model\":\"gemini-4-neon-medium\",\"input_tokens\":2000,\"cache_read_tokens\":10000,\"output_tokens\":200,\"created_at\":\"2026-12-29T17:34:00Z\"}\n",
        );

        let mut meta = HashMap::new();
        meta.insert(
            parent_id.to_string(),
            SummaryMeta {
                title: "48L Align Context".to_string(),
                is_running: false,
                ..SummaryMeta::default()
            },
        );

        for i in 0..20 {
            let cid = format!("child-{i:02}-0000-0000-0000-000000000000");
            write_chat(
                &tmp,
                &cid,
                "{\"type\":\"USER_INPUT\",\"content\":\"<USER_REQUEST>Do NOT call any file tools</USER_REQUEST>\"}\n{\"model\":\"gemini-4-carbon-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-29T17:34:30Z\"}\n",
            );
            meta.insert(
                cid,
                SummaryMeta {
                    parent_conversation_id: parent_id.to_string(),
                    agent_name: "self".to_string(),
                    is_child: true,
                    is_running: true,
                    ..SummaryMeta::default()
                },
            );
        }

        let cache = TokenBurnCache::new();
        let (snap_run, _) = cache.refresh_from_dir(&tmp, &meta, now, 2, 10, true);
        assert_eq!(snap_run.active_chats.len(), 1, "20 children must fold inside parent");
        assert_eq!(snap_run.guardrail.active_carbon_count, 0, "children must not trip top-level Carbon cap");
        let p = &snap_run.active_chats[0];
        assert_eq!(p.conversation_id, parent_id);
        assert!(p.is_running);
        assert_eq!(p.running_child_count, 20);
        assert_eq!(p.running_children.len(), 20);
        assert_eq!(p.running_children[0].label, "Do NOT call any file tools");

        for (cid, m) in meta.iter_mut() {
            if cid != parent_id {
                m.is_running = false;
            }
        }
        let (snap_idle, changed) = cache.refresh_from_dir(&tmp, &meta, now, 2, 10, true);
        assert!(changed);
        assert_eq!(snap_idle.active_chats.len(), 1);
        assert_eq!(snap_idle.active_chats[0].running_child_count, 0);
        assert!(snap_idle.active_chats[0].running_children.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}
