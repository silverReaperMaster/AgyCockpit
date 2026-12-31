//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_token_burn_10m.rs
//!
//! 1. RESPONSIBILITY:
//!    - Cycle-safe subagent/workflow root-parent tree rollup (`resolve_root_parent_id`), running child folding into parent `ActiveFrontierChat` rows, and 10-minute Top Burners grouping (`build_top_burners_10m`).
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `Conv10mAcc`, `BLOAT_LATEST_CONTEXT_THRESHOLD`, `COLD_CACHE_HIT_THRESHOLD_PCT`, `COLD_CACHE_FRESH_PER_TURN_THRESHOLD`, `resolve_root_parent_id`, `format_running_child_label`, `fold_running_children_into_active_chats`, and `build_top_burners_10m`.
//!    - Excludes: Multi-window `5h`/`24h`/`7d`/`all` bucket aggregation (`agy_token_burn_agg.rs`) and `transcript.jsonl` scanning (`agy_transcript_scan.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Bound `resolve_root_parent_id` traversal at `8` hops with self-cycle detection so malformed parent links can never infinite-loop.
//!    - Cap attached `running_children` at `32` per parent while preserving the exact `running_child_count` total.
//! 4. DATA & MUTABILITY:
//!    - Pure in-memory grouping over `HashMap<String, Conv10mAcc>` and `&HashMap<String, SummaryMeta>`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and 20-child workflow folding + subagent nesting unit tests.

use std::collections::{HashMap, HashSet};

use crate::agy_summaries_meta::SummaryMeta;
use crate::agy_token_burn::{
    ActiveFrontierChat, ActiveChildChat, Burn10mBurnerDto, Burn10mChildDto,
};
use crate::agy_transcript_scan::{
    compute_cache_hit_pct, human_model_name, is_high_tier_model, round1, round2,
};

pub(crate) const BLOAT_LATEST_CONTEXT_THRESHOLD: u64 = 180_000;
pub(crate) const COLD_CACHE_HIT_THRESHOLD_PCT: f64 = 88.0;
pub(crate) const COLD_CACHE_FRESH_PER_TURN_THRESHOLD: u64 = 25_000;

const BURN_10M_TOP_BURNERS: usize = 5;
const BURN_10M_MAX_SUBAGENTS_PER_PARENT: usize = 4;
const MAX_RUNNING_CHILDREN_PER_PARENT: usize = 32;

#[derive(Default)]
pub(crate) struct Conv10mAcc {
    pub label: String,
    pub latest_ts: u64,
    pub latest_model: String,
    pub latest_is_carbon: bool,
    pub latest_context: u64,
    pub turns: u64,
    pub fresh_in: u64,
    pub cache_read: u64,
    pub weighted_tokens: u64,
    pub cost: f64,
}

#[derive(Default)]
struct Parent10mGroup {
    self_acc: Option<Conv10mAcc>,
    children: Vec<(String, Conv10mAcc)>,
}

/// Walks `parent_conversation_id` links up to the root ancestor (cycle-safe, max 8 hops).
pub(crate) fn resolve_root_parent_id<'a>(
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

pub(crate) fn format_subagent_label(
    conv_id: &str,
    meta: Option<&SummaryMeta>,
    fallback_label: &str,
) -> String {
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

pub(crate) fn format_running_child_label(
    conv_id: &str,
    meta: Option<&SummaryMeta>,
    tr_label: &str,
) -> String {
    if let Some(title) = meta.map(|m| m.title.trim()).filter(|s| !s.is_empty()) {
        return title.to_string();
    }
    if !tr_label.trim().is_empty() {
        return tr_label.trim().to_string();
    }
    format_subagent_label(conv_id, meta, "")
}

/// Attaches brand-new summary-only running children and folds each root parent's running children into `active_chats`.
pub(crate) fn fold_running_children_into_active_chats(
    summaries_meta: &HashMap<String, SummaryMeta>,
    seen_transcript_ids: &HashSet<String>,
    seen_active_ids: &mut HashSet<String>,
    mut running_children_by_parent: HashMap<String, (u64, Vec<ActiveChildChat>)>,
    active_chats: &mut Vec<ActiveFrontierChat>,
    now: u64,
    authoritative_meta: bool,
) {
    for (cid, meta) in summaries_meta {
        if seen_transcript_ids.contains(cid) || !meta.is_child || meta.archived || !meta.is_running
        {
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
            conversation_id: cid.clone(),
            agent_name: meta.agent_name.clone(),
            label: format_running_child_label(cid, Some(meta), ""),
            model: "Pending".to_string(),
            is_carbon: false,
            is_running: true,
            last_turn_age_secs: child_age,
        });
    }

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
            active_chats.push(ActiveFrontierChat {
                conversation_id: root_id,
                project_id: pmeta.map(|m| m.project_id.clone()).unwrap_or_default(),
                label: p_label,
                model: "Pending".to_string(),
                last_turn_age_secs: if p_ts > 0 {
                    now.saturating_sub(p_ts) / 1000
                } else {
                    0
                },
                is_running: true,
                running_child_count: count,
                running_children: children,
                ..ActiveFrontierChat::default()
            });
        }
    }
}

/// Groups 10-minute conversation accumulators under their root parent and ranks top 5 burners.
pub(crate) fn build_top_burners_10m(
    by_conv_10m: HashMap<String, Conv10mAcc>,
    summaries_meta: &HashMap<String, SummaryMeta>,
    weighted_10m_tokens: u64,
) -> Vec<Burn10mBurnerDto> {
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
                Some(s) if !s.latest_model.is_empty() => {
                    (s.latest_model.as_str(), s.latest_is_carbon)
                }
                _ => (top_child_model.as_str(), top_child_is_carbon),
            };

            let avg_context =
                total_fresh_in.saturating_add(total_cache_read) / total_turns.max(1);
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
    top_burners_10m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_cockpit::now_ms;
    use crate::agy_radar_parse::parse_rfc3339_ms;
    use crate::agy_token_burn::TokenBurnCache;
    use std::fs;
    use std::path::Path;

    fn write_chat(root: &Path, cid: &str, lines: &str) {
        let log_dir = root.join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(log_dir.join("transcript.jsonl"), lines).unwrap();
    }

    #[test]
    fn nests_dispatched_subagents_and_folds_running_workflow_children_under_root_parent() {
        let tmp = std::env::temp_dir().join(format!("agy_burn_sub_fold_{}", now_ms()));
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
        assert_eq!(snap_run.active_chats.len(), 1);
        assert_eq!(snap_run.guardrail.active_carbon_count, 0);
        let p = &snap_run.active_chats[0];
        assert_eq!(p.conversation_id, parent_id);
        assert!(p.is_running);
        assert_eq!(p.running_child_count, 20);
        assert_eq!(snap_run.top_burners_10m[0].subagent_count, 20);

        for (cid, m) in &mut meta {
            if cid != parent_id {
                m.is_running = false;
            }
        }
        let (snap_idle, changed) = cache.refresh_from_dir(&tmp, &meta, now, 2, 10, true);
        assert!(changed);
        assert_eq!(snap_idle.active_chats[0].running_child_count, 0);

        let _ = fs::remove_dir_all(&tmp);
    }
}
