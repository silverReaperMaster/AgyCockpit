//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_token_burn.rs
//!
//! 1. RESPONSIBILITY:
//!    - Incremental `(file_len, modified_ms)` `TokenBurnCache` and public DTO contract (`ActiveFrontierChat`, `TokenBurnSnapshot`, `HudTokenBurnDto`) powering Active Chats (`10m` / `1h` / `4h`) and the `10m` Frontier Slot Alarm.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: Public token-burn/active-chat DTOs, window preset helpers, and `TokenBurnCache`.
//!    - Excludes: `conversation_summaries.db` reads (`agy_summaries_meta.rs`), `transcript.jsonl` line parsing (`agy_transcript_scan.rs`), and bucket aggregation math (`agy_token_burn_agg.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Re-parse only `transcript.jsonl` files whose `(file_len, modified_ms)` changed since the previous tick; never spawn external subprocesses.
//!    - Keep `CARBON_ALARM_WINDOW_MINS` pinned at `10 m` regardless of the user's `10m` / `1h` / `4h` Active Chats display window.
//! 4. DATA & MUTABILITY:
//!    - Holds cached `HashMap<PathBuf, CachedTranscript>` and latest `TokenBurnSnapshot` inside `Arc<Mutex<TokenBurnCacheInner>>`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and Frontier slot alarm + window preset stability unit tests.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::agy_cockpit::now_ms;
use crate::agy_radar_parse::{brain_dir_path, summaries_db_path};
use crate::agy_token_burn_agg::aggregate_snapshot;
use crate::agy_transcript_scan::{
    CachedTranscript, discover_transcript_files, parse_transcript_file,
};

pub(crate) use crate::agy_summaries_meta::{
    SummaryMeta, is_ls_child_conversation, load_summary_meta_map,
};

pub const DEFAULT_CARBON_CHAT_CAP: usize = 2;
pub const CARBON_ALARM_WINDOW_MINS: u64 = 10;
pub const DEFAULT_ACTIVE_WINDOW_MINS: u64 = 10;
const DEFAULT_DAYS_WINDOW: u64 = 7;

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
pub struct ActiveFrontierChat {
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
    pub active_chats: Vec<ActiveFrontierChat>,
    pub active_carbon_chats: Vec<ActiveFrontierChat>,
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

/// Lightweight telemetry slice shipped inside `GET /api/cockpit/hud` for the Desktop HUD strip.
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
                .map(|c| {
                    if c.is_carbon {
                        format!("[C] {}", c.label)
                    } else {
                        c.label.clone()
                    }
                })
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
    pub(crate) fn refresh_from_dir(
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
            if needs_parse
                && let Some(parsed) = parse_transcript_file(&path, conv_id, file_len, modified_ms)
            {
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

    pub fn refresh_default(
        &self,
        carbon_cap: usize,
        active_window_mins: u64,
    ) -> (TokenBurnSnapshot, bool) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_radar_parse::parse_rfc3339_ms;
    use std::fs;

    fn write_chat(root: &Path, cid: &str, lines: &str) {
        let log_dir = root.join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(log_dir.join("transcript.jsonl"), lines).unwrap();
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
        assert_eq!(
            (
                snap1.guardrail.active_carbon_count,
                snap1.guardrail.carbon_chat_cap,
                snap1.guardrail.active_chats_10m
            ),
            (3, 2, 4)
        );

        let mut meta2 = HashMap::new();
        meta2.insert(
            "c3".to_string(),
            SummaryMeta {
                title: "Stray 3".to_string(),
                archived: true,
                ..SummaryMeta::default()
            },
        );
        let (snap2, changed2) = cache.refresh_from_dir(&tmp, &meta2, now, 2, 10, false);
        assert!(changed2);
        assert_eq!(snap2.guardrail.status, "YELLOW_CARBON_FULL");
        assert_eq!(snap2.guardrail.active_carbon_count, 2);

        meta2.insert(
            "c2".to_string(),
            SummaryMeta {
                title: "Subagent".to_string(),
                is_child: true,
                ..SummaryMeta::default()
            },
        );
        let (snap3, _) = cache.refresh_from_dir(&tmp, &meta2, now, 2, 10, false);
        assert_eq!(snap3.guardrail.status, "GREEN_OK");
        assert_eq!(snap3.guardrail.active_carbon_count, 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn active_window_presets_and_10m_weighted_buckets_stay_consistent() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_win_10m_{}", now_ms()));
        let now = parse_rfc3339_ms("2026-12-21T20:00:00Z").unwrap();

        write_chat(&tmp, "c_5m", "{\"model\":\"gemini-helium-medium\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":200,\"created_at\":\"2026-12-21T19:51:00Z\"}\n");
        write_chat(&tmp, "c_30m", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T19:30:00Z\"}\n");
        write_chat(&tmp, "c_3h", "{\"model\":\"gemini-4-carbon-high\",\"input_tokens\":1000,\"cache_read_tokens\":0,\"output_tokens\":100,\"created_at\":\"2026-12-21T17:00:00Z\"}\n");

        let cache = TokenBurnCache::new();
        let (s10, _) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 10, false);
        let (s60, changed60) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 60, false);
        let (s240, changed240) = cache.refresh_from_dir(&tmp, &HashMap::new(), now, 2, 240, false);

        assert!(changed60 && changed240);
        assert_eq!(s10.guardrail.active_chats_10m, 1);
        assert_eq!(s60.guardrail.active_chats_10m, 2);
        assert_eq!(s240.guardrail.active_chats_10m, 3);
        assert_eq!(s240.guardrail.active_carbon_count, 0);
        assert_eq!(s10.weighted_10m_tokens, 2_000);
        assert_eq!(s60.weighted_10m_tokens, s10.weighted_10m_tokens);
        assert_eq!(s10.buckets_10m_2m, [2_000, 0, 0, 0, 0]);

        let _ = fs::remove_dir_all(&tmp);
    }
}
