//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_summaries_meta.rs
//!
//! 1. RESPONSIBILITY:
//!    - Read-only `conversation_summaries.db` metadata loader, subagent/child conversation classifier, and raw protobuf parent-UUID recovery (`*$<uuid>` / `2$<uuid>`).
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `SummaryMeta`, `extract_parent_uuid_from_raw_summary`, `is_ls_child_conversation`, and `load_summary_meta_map`.
//!    - Excludes: `transcript.jsonl` parsing (`agy_transcript_scan.rs`) and multi-window token aggregation (`agy_token_burn_agg.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Open `conversation_summaries.db` strictly with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` and bounded `600 ms` busy timeout; never mutate Antigravity's DB.
//!    - Support progressive schema fallbacks (`13` -> `12` -> `10` -> `9` -> `7` -> `4` columns) across Antigravity versions without failing.
//! 4. DATA & MUTABILITY:
//!    - Pure read-only SQLite loader returning an owned `HashMap<String, SummaryMeta>` per pass.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `extracts_workflow_parent_uuid_and_ignores_self_uuid_in_raw_summary` unit tests.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::agy_radar_parse::parse_rfc3339_ns;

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
pub(crate) fn extract_parent_uuid_from_raw_summary(
    conv_id: &str,
    raw_blob: &[u8],
) -> Option<String> {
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

#[allow(clippy::too_many_arguments)]
fn build_summary_entry(
    cid: &str,
    title: String,
    parent: String,
    depth: i64,
    status: String,
    not_idle: i64,
    killed: i64,
    project_id: String,
    agent_name: String,
    lmt_raw: Option<&str>,
    source: String,
    step_count: i64,
    raw_summary: Option<&[u8]>,
) -> SummaryMeta {
    let agent_clean = agent_name.trim().to_string();
    let mut parent_clean = parent.trim().to_string();
    if parent_clean.is_empty()
        && let Some(blob) = raw_summary
        && let Some(recovered) = extract_parent_uuid_from_raw_summary(cid, blob)
    {
        parent_clean = recovered;
    }
    let is_child = !parent_clean.is_empty() || !agent_clean.is_empty() || depth > 0 || killed != 0;
    let last_modified_ns = lmt_raw.and_then(parse_rfc3339_ns);
    let last_modified_ms = last_modified_ns.map(|ns| ns / 1_000_000);
    let is_running = status == "CASCADE_RUN_STATUS_RUNNING" || not_idle != 0;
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
    }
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
                let entry = build_summary_entry(
                    &cid, title, parent, depth, status, not_idle, killed, project_id,
                    agent_name, Some(&lmt_raw), source, step_count, Some(&raw_summary),
                );
                map.insert(cid, entry);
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
                    let entry = build_summary_entry(
                        &cid, title, parent, depth, status, not_idle, killed, project_id,
                        agent_name, Some(&lmt_raw), source, step_count, None,
                    );
                    map.insert(cid, entry);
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
                    let entry = build_summary_entry(
                        &cid, title, parent, depth, status, not_idle, killed, project_id,
                        agent_name, Some(&lmt_raw), String::new(), 1, None,
                    );
                    map.insert(cid, entry);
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
                    let entry = build_summary_entry(
                        &cid, title, parent, depth, status, not_idle, killed, project_id,
                        agent_name, None, String::new(), 1, None,
                    );
                    map.insert(cid, entry);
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
                    let entry = build_summary_entry(
                        &cid, title, parent, depth, status, not_idle, killed, project_id,
                        String::new(), None, String::new(), 1, None,
                    );
                    map.insert(cid, entry);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_workflow_parent_uuid_and_ignores_self_uuid_in_raw_summary() {
        let parent_id = "d42b80e2-1056-4dcf-a775-a2a11ad32d66";
        let child_id = "7af74bce-9930-41ce-87cc-c86aed7fca84";
        let mut wf_blob = Vec::new();
        wf_blob.extend_from_slice(b"prefix");
        wf_blob.extend_from_slice(&[0x32, 0x24]);
        wf_blob.extend_from_slice(parent_id.as_bytes());
        wf_blob.extend_from_slice(b"suffix");
        assert_eq!(
            extract_parent_uuid_from_raw_summary(child_id, &wf_blob).as_deref(),
            Some(parent_id)
        );

        let mut direct_blob = wf_blob.clone();
        let direct_parent = "11111111-2222-3333-4444-555555555555";
        direct_blob.extend_from_slice(&[0x2a, 0x24]);
        direct_blob.extend_from_slice(direct_parent.as_bytes());
        assert_eq!(
            extract_parent_uuid_from_raw_summary(child_id, &direct_blob).as_deref(),
            Some(direct_parent)
        );

        let mut top_blob = Vec::new();
        top_blob.extend_from_slice(&[0x32, 0x24]);
        top_blob.extend_from_slice(parent_id.as_bytes());
        assert_eq!(
            extract_parent_uuid_from_raw_summary(parent_id, &top_blob),
            None
        );
    }
}
