//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_token_burn_agg.rs
//!
//! 1. RESPONSIBILITY:
//!    - Pure multi-window token-burn and active-chat aggregator (`10 m` 2m-buckets, `5 h`, `24 h`, `7 d`, `all`) flagging context bloat (`>= 180K`) and cold caches.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `aggregate_snapshot`, `BucketAcc`, and `ConvAcc`.
//!    - Excludes: Subagent root-parent tree rollup & 10-minute Top Burners grouping (`agy_token_burn_10m.rs`), `transcript.jsonl` scanning (`agy_transcript_scan.rs`), and `TokenBurnCache` (`agy_token_burn.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Count a chat toward `active_carbon_count` ONLY when top-level (`!is_child`), unarchived, not deleted, its latest turn is a frontier model, and it is running or active within the `10 m` alarm window.
//!    - Flag `is_bloated` strictly from `latest_context >= 180_000` so compacted threads clear their bloat badge immediately on the next turn.
//! 4. DATA & MUTABILITY:
//!    - Pure deterministic function over `&HashMap<PathBuf, CachedTranscript>` and `&HashMap<String, SummaryMeta>`; zero filesystem or SQLite side effects.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and context bloat, compaction clearing, and cold-cache unit tests.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::agy_summaries_meta::SummaryMeta;
use crate::agy_token_burn::{
    ActiveFrontierChat, ActiveChildChat, CARBON_ALARM_WINDOW_MINS, TokenBurnBucket, TokenBurnConvRow,
    TokenBurnGuardrail, TokenBurnModelRow, TokenBurnSnapshot, normalize_active_window_mins,
};
use crate::agy_token_burn_10m::{
    BLOAT_LATEST_CONTEXT_THRESHOLD, COLD_CACHE_FRESH_PER_TURN_THRESHOLD,
    COLD_CACHE_HIT_THRESHOLD_PCT, Conv10mAcc, build_top_burners_10m,
    fold_running_children_into_active_chats, format_running_child_label, resolve_root_parent_id,
};
use crate::agy_transcript_scan::{
    CachedTranscript, ParsedTurn, compute_cache_hit_pct, human_model_name, is_high_tier_model,
    round1, round2, weighted_effective_tokens_from_cost,
};

const TOP_CONVS_LIMIT: usize = 6;
const COMPACT_CANDIDATES_LIMIT: usize = 5;
const BURN_10M_BUCKET_MS: u64 = 2 * 60_000;
const MS_PER_HOUR: u64 = 3_600_000;
const MS_PER_DAY: u64 = 86_400_000;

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

pub(crate) fn aggregate_snapshot(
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
    let mut active_chats: Vec<ActiveFrontierChat> = Vec::new();
    let mut active_carbon_chats: Vec<ActiveFrontierChat> = Vec::new();
    let mut seen_transcript_ids: HashSet<String> = HashSet::with_capacity(files.len());
    let mut seen_active_ids: HashSet<String> = HashSet::new();
    let mut running_children_by_parent: HashMap<String, (u64, Vec<ActiveChildChat>)> =
        HashMap::new();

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

        let (
            mut latest_ts,
            mut latest_model,
            mut latest_is_carbon,
            mut latest_context,
            mut turns_in_win,
        ) = (0u64, String::new(), false, 0u64, 0u64);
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
            let Some(ts) = t.ts_ms else { continue };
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
                if t.is_carbon {
                    c.carbon_turns += 1;
                }
                if c.label.is_empty() {
                    c.label = display_label.clone();
                }
                if ts >= t_24h {
                    c.last_24h = true;
                }
                if ts >= c.latest_ts {
                    c.latest_ts = ts;
                    c.latest_context = t.fresh_in.saturating_add(t.cache_read);
                }
            }
            if ts >= t_24h {
                w_24h.add(t, Some(&tr.conv_id));
                by_model_24h
                    .entry(human_model_name(&t.raw_model))
                    .or_default()
                    .add(t, Some(&tr.conv_id));
                if t.is_carbon {
                    carbon_24h_cost += t.cost;
                    carbon_24h_turns += 1;
                }
            }
            if ts >= t_5h {
                w_5h.add(t, Some(&tr.conv_id));
            }
        }

        if is_child
            && !is_archived
            && is_running
            && let Some(root_id) = resolve_root_parent_id(&tr.conv_id, summaries_meta)
        {
            let child_ts = last_activity_ms.max(
                meta.and_then(|m| m.last_modified_ms)
                    .filter(|&ms| ms > 0)
                    .map(|ms| ms as u64)
                    .unwrap_or(0),
            );
            let child_age = if child_ts > 0 {
                now.saturating_sub(child_ts) / 1000
            } else {
                0
            };
            let entry = running_children_by_parent
                .entry(root_id.to_string())
                .or_default();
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
        let in_active_view =
            eligible && (is_running || (last_activity_ms >= t_active_win && events_in_win > 0));
        let in_carbon_alarm = eligible
            && latest_is_carbon
            && (is_running || (last_activity_ms >= t_carbon_alarm && events_10m_strict > 0));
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
            let entry = ActiveFrontierChat {
                conversation_id: tr.conv_id.clone(),
                project_id: meta.map(|m| m.project_id.clone()).unwrap_or_default(),
                label: display_label,
                model: if latest_model.is_empty() {
                    "Pending".to_string()
                } else {
                    human_model_name(&latest_model)
                },
                turns_10m: turns_in_win,
                last_turn_age_secs: if last_activity_ms > 0 {
                    now.saturating_sub(last_activity_ms) / 1000
                } else {
                    0
                },
                events_10m: events_in_win,
                is_carbon: latest_is_carbon,
                is_running,
                total_turns: chat_total_turns,
                avg_context,
                cache_hit_pct,
                fresh_per_turn,
                is_high_tier,
                is_bloated,
                is_cold_cache,
                ..ActiveFrontierChat::default()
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

    fold_running_children_into_active_chats(
        summaries_meta,
        &seen_transcript_ids,
        &mut seen_active_ids,
        running_children_by_parent,
        &mut active_chats,
        now,
        authoritative_meta,
    );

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
    models_24h.sort_by(|a, b| {
        b.api_equiv_usd
            .partial_cmp(&a.api_equiv_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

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
        if c.last_24h && c.latest_context >= BLOAT_LATEST_CONTEXT_THRESHOLD {
            compact_candidates.push(row.clone());
        }
        top_conversations.push(row);
    }

    top_conversations.sort_by(|a, b| {
        b.api_equiv_usd
            .partial_cmp(&a.api_equiv_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    top_conversations.truncate(TOP_CONVS_LIMIT);
    compact_candidates.sort_by(|a, b| {
        b.api_equiv_usd
            .partial_cmp(&a.api_equiv_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    compact_candidates.truncate(COMPACT_CANDIDATES_LIMIT);

    let top_burners_10m = build_top_burners_10m(by_conv_10m, summaries_meta, weighted_10m_tokens);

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
        let cold = snap
            .active_chats
            .iter()
            .find(|c| c.conversation_id == "conv_cold")
            .unwrap();
        assert!(cold.is_high_tier && cold.is_cold_cache && cold.is_bloated);
        assert!((cold.cache_hit_pct - 80.0).abs() < 0.1);

        let med = snap
            .active_chats
            .iter()
            .find(|c| c.conversation_id == "conv_med")
            .unwrap();
        assert!(!med.is_high_tier && !med.is_cold_cache && !med.is_bloated);

        let cold_burner = snap
            .top_burners_10m
            .iter()
            .find(|b| b.conversation_id == "conv_cold")
            .unwrap();
        assert!(cold_burner.is_cold_cache && cold_burner.is_bloated);
    }

    #[test]
    fn bloat_flag_clears_after_compact_and_ignores_turn_count() {
        let now = 1_700_000_000_000u64;
        let mut files = HashMap::new();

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
        let compacted = snap
            .active_chats
            .iter()
            .find(|c| c.conversation_id == "conv_compacted")
            .unwrap();
        assert!(!compacted.is_bloated);
        let heavy = snap
            .active_chats
            .iter()
            .find(|c| c.conversation_id == "conv_heavy")
            .unwrap();
        assert!(heavy.is_bloated);
        assert_eq!(snap.compact_candidates.len(), 1);
        assert_eq!(snap.compact_candidates[0].conversation_id, "conv_heavy");
    }
}
