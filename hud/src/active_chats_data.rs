//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/active_chats_data.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable Active Chats row merging, deduplication, priority sorting (`WAITING` -> `UNREAD` -> `RUN`/read), inline child subagent expansion, and drawer height math.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{collections::HashSet, time}, crate::state_types
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Float `WAITING` chats above `UNREAD` and read chats, collapse running child subagent trees unless explicitly expanded, and bucket ages coarsely (`<1m`, `Nm`, `Nh Mm`) for `0 Hz` idle redraw.
//!    - Never:     Never introduce OS-specific dependencies or `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `DrawerChatRow`, `build_display_chat_rows`, `count_display_chat_rows`, `compute_active_chats_drawer_height`, and Main Priority Project matching helpers.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state_types::{HudActiveChatRow, HudUnreadChatRow};

pub const MAX_VISIBLE_ACTIVE_CHAT_ROWS: usize = 8;
pub const ACTIVE_CHATS_HEADER_H: i32 = 34;
pub const ACTIVE_CHATS_ROW_H: i32 = 30;
pub const ACTIVE_CHATS_BOTTOM_PAD: i32 = 10;

/// Merged row shown inside the Active Chats drawer so waiting/unread chats outside the active window
/// still surface and clear live in `agy-hud`.
pub struct DrawerChatRow<'a> {
    pub conversation_id: &'a str,
    pub project_id: &'a str,
    pub project_name: &'a str,
    pub spine_hex: &'a str,
    pub label: &'a str,
    pub model: &'a str,
    pub last_turn_age_secs: u64,
    pub is_frontier: bool,
    pub is_running: bool,
    pub recently_renamed: bool,
    pub cache_hit_pct: f64,
    pub is_bloated: bool,
    pub is_cold_cache: bool,
    pub is_unread: bool,
    pub marked_as_unread: bool,
    pub is_waiting: bool,
    pub is_outside_window_unread: bool,
    pub running_child_count: usize,
    pub children_expanded: bool,
    pub is_child_subrow: bool,
    pub agent_name: &'a str,
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn push_parent_with_optional_children<'a>(
    out: &mut Vec<DrawerChatRow<'a>>,
    parent: &'a HudActiveChatRow,
    expanded_children_parents: &[String],
) {
    let is_expanded = parent.running_child_count > 0
        && !parent.running_children.is_empty()
        && expanded_children_parents
            .iter()
            .any(|id| id == &parent.conversation_id);
    out.push(DrawerChatRow {
        conversation_id: &parent.conversation_id,
        project_id: &parent.project_id,
        project_name: &parent.project_name,
        spine_hex: &parent.spine_hex,
        label: &parent.label,
        model: &parent.model,
        last_turn_age_secs: parent.last_turn_age_secs,
        is_frontier: parent.is_frontier,
        is_running: parent.is_running,
        recently_renamed: parent.recently_renamed,
        cache_hit_pct: parent.cache_hit_pct,
        is_bloated: parent.is_bloated,
        is_cold_cache: parent.is_cold_cache,
        is_unread: parent.is_unread,
        marked_as_unread: parent.marked_as_unread,
        is_waiting: parent.is_waiting && !parent.is_running,
        is_outside_window_unread: false,
        running_child_count: parent.running_child_count,
        children_expanded: is_expanded,
        is_child_subrow: false,
        agent_name: "",
    });
    if is_expanded {
        for ch in &parent.running_children {
            out.push(DrawerChatRow {
                conversation_id: &ch.conversation_id,
                project_id: &parent.project_id,
                project_name: &parent.project_name,
                spine_hex: &parent.spine_hex,
                label: &ch.label,
                model: &ch.model,
                last_turn_age_secs: ch.last_turn_age_secs,
                is_frontier: ch.is_frontier,
                is_running: ch.is_running,
                recently_renamed: false,
                cache_hit_pct: 0.0,
                is_bloated: false,
                is_cold_cache: false,
                is_unread: false,
                marked_as_unread: false,
                is_waiting: false,
                is_outside_window_unread: false,
                running_child_count: 0,
                children_expanded: false,
                is_child_subrow: true,
                agent_name: if ch.agent_name.trim().is_empty() {
                    "child"
                } else {
                    ch.agent_name.trim()
                },
            });
        }
    }
}

pub fn build_display_chat_rows<'a>(
    active_chats: &'a [HudActiveChatRow],
    unread_chats: &'a [HudUnreadChatRow],
    waiting_chats: &'a [HudUnreadChatRow],
    expanded_children_parents: &[String],
) -> Vec<DrawerChatRow<'a>> {
    let now_ms = current_epoch_ms();
    let mut seen: HashSet<&'a str> =
        HashSet::with_capacity(active_chats.len() + waiting_chats.len());
    let mut out: Vec<DrawerChatRow<'a>> =
        Vec::with_capacity(active_chats.len() + unread_chats.len() + waiting_chats.len());

    let mut active_waiting: Vec<&'a HudActiveChatRow> = Vec::new();
    let mut active_unread: Vec<&'a HudActiveChatRow> = Vec::new();
    let mut active_read: Vec<&'a HudActiveChatRow> = Vec::new();

    for c in active_chats {
        seen.insert(c.conversation_id.as_str());
        if c.is_waiting && !c.is_running {
            active_waiting.push(c);
        } else if c.is_unread {
            active_unread.push(c);
        } else {
            active_read.push(c);
        }
    }

    for c in active_waiting {
        push_parent_with_optional_children(&mut out, c, expanded_children_parents);
    }

    for w in waiting_chats {
        if !w.is_waiting || !seen.insert(w.conversation_id.as_str()) {
            continue;
        }
        let age_secs = w
            .last_modified_time_ms
            .filter(|&ms| ms > 0 && now_ms > ms)
            .map(|ms| ((now_ms - ms) / 1000) as u64)
            .unwrap_or(0);
        out.push(DrawerChatRow {
            conversation_id: &w.conversation_id,
            project_id: &w.project_id,
            project_name: &w.project_name,
            spine_hex: &w.spine_hex,
            label: &w.label,
            model: "",
            last_turn_age_secs: age_secs,
            is_frontier: false,
            is_running: false,
            recently_renamed: false,
            cache_hit_pct: 0.0,
            is_bloated: false,
            is_cold_cache: false,
            is_unread: w.is_unread,
            marked_as_unread: w.marked_as_unread,
            is_waiting: true,
            is_outside_window_unread: true,
            running_child_count: 0,
            children_expanded: false,
            is_child_subrow: false,
            agent_name: "",
        });
    }

    for c in active_unread {
        push_parent_with_optional_children(&mut out, c, expanded_children_parents);
    }

    for u in unread_chats {
        if !u.is_unread || !seen.insert(u.conversation_id.as_str()) {
            continue;
        }
        let age_secs = u
            .last_modified_time_ms
            .filter(|&ms| ms > 0 && now_ms > ms)
            .map(|ms| ((now_ms - ms) / 1000) as u64)
            .unwrap_or(0);
        out.push(DrawerChatRow {
            conversation_id: &u.conversation_id,
            project_id: &u.project_id,
            project_name: &u.project_name,
            spine_hex: &u.spine_hex,
            label: &u.label,
            model: "",
            last_turn_age_secs: age_secs,
            is_frontier: false,
            is_running: u.is_running,
            recently_renamed: false,
            cache_hit_pct: 0.0,
            is_bloated: false,
            is_cold_cache: false,
            is_unread: true,
            marked_as_unread: u.marked_as_unread,
            is_waiting: u.is_waiting && !u.is_running,
            is_outside_window_unread: true,
            running_child_count: 0,
            children_expanded: false,
            is_child_subrow: false,
            agent_name: "",
        });
    }

    for c in active_read {
        push_parent_with_optional_children(&mut out, c, expanded_children_parents);
    }
    out
}

pub fn count_display_chat_rows(
    active_chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
    waiting_chats: &[HudUnreadChatRow],
    expanded_children_parents: &[String],
) -> usize {
    let mut seen: HashSet<&str> = HashSet::with_capacity(active_chats.len() + waiting_chats.len());
    let mut expanded_child_rows = 0usize;
    for c in active_chats {
        seen.insert(c.conversation_id.as_str());
        if c.running_child_count > 0
            && !c.running_children.is_empty()
            && expanded_children_parents
                .iter()
                .any(|id| id == &c.conversation_id)
        {
            expanded_child_rows += c.running_children.len();
        }
    }
    let extra_wait = waiting_chats
        .iter()
        .filter(|w| w.is_waiting && seen.insert(w.conversation_id.as_str()))
        .count();
    let extra_unread = unread_chats
        .iter()
        .filter(|u| u.is_unread && seen.insert(u.conversation_id.as_str()))
        .count();
    active_chats.len() + extra_wait + extra_unread + expanded_child_rows
}

pub fn preset_short_label(mins: u64) -> &'static str {
    match mins {
        60 => "1h",
        240 => "4h",
        _ => "10m",
    }
}

pub fn preset_button_label(mins: u64) -> &'static str {
    match mins {
        60 => "1 hour ▾",
        240 => "4 hours ▾",
        _ => "10 min ▾",
    }
}

pub fn preset_empty_label(mins: u64) -> &'static str {
    match mins {
        60 => "1 hour",
        240 => "4 hours",
        _ => "10 minutes",
    }
}

pub fn compute_active_chats_drawer_height(
    chats: &[HudActiveChatRow],
    unread_chats: &[HudUnreadChatRow],
    waiting_chats: &[HudUnreadChatRow],
    expanded_children_parents: &[String],
    dropdown_open: bool,
) -> i32 {
    let row_cnt = count_display_chat_rows(
        chats,
        unread_chats,
        waiting_chats,
        expanded_children_parents,
    );
    let vis_rows = row_cnt.clamp(1, MAX_VISIBLE_ACTIVE_CHAT_ROWS) as i32;
    let normal = ACTIVE_CHATS_HEADER_H + vis_rows * ACTIVE_CHATS_ROW_H + ACTIVE_CHATS_BOTTOM_PAD;
    if dropdown_open {
        normal.max(ACTIVE_CHATS_HEADER_H + 3 * ACTIVE_CHATS_ROW_H + ACTIVE_CHATS_BOTTOM_PAD + 8)
    } else {
        normal
    }
}

pub fn format_age_short(secs: u64) -> String {
    if secs < 60 {
        "<1m".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    }
}

/// Strips a leading project color circle emoji (e.g. `🔵 `, `🟠 `, `🔴 `) because the row already renders a crisp color spine + project column.
pub fn strip_leading_color_emoji(label: &str) -> &str {
    let trimmed = label.trim_start();
    let mut chars = trimmed.chars();
    if let Some(first) = chars.next()
        && matches!(
            first,
            '🔵' | '🟠' | '🔴' | '🟢' | '🟣' | '🟡' | '🟤' | '⚪' | '⚫' | '🩵' | '🩷' | '🩶'
        )
    {
        return chars.as_str().trim_start();
    }
    trimmed
}

/// Returns `true` when a drawer chat row belongs to the current Main Priority Project.
pub fn is_main_project_row(chat: &DrawerChatRow<'_>, main_id: &str, main_name: &str) -> bool {
    let mid = main_id.trim();
    let mname = main_name.trim();
    if !mid.is_empty()
        && !chat.project_id.trim().is_empty()
        && chat.project_id.trim().eq_ignore_ascii_case(mid)
    {
        return true;
    }
    if !mname.is_empty() && !chat.project_name.trim().is_empty() {
        let cname = strip_leading_color_emoji(chat.project_name);
        let target = strip_leading_color_emoji(mname);
        if cname.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_types::HudActiveChildChatRow;

    #[test]
    fn format_age_short_uses_coarse_zero_hz_minute_and_hour_buckets() {
        assert_eq!(format_age_short(0), "<1m");
        assert_eq!(format_age_short(59), "<1m");
        assert_eq!(format_age_short(60), "1m");
        assert_eq!(format_age_short(590), "9m");
        assert_eq!(format_age_short(3600), "1h");
        assert_eq!(format_age_short(5400), "1h 30m");
        assert_eq!(preset_short_label(10), "10m");
        assert_eq!(preset_short_label(60), "1h");
        assert_eq!(preset_short_label(240), "4h");
        assert!(compute_active_chats_drawer_height(&[], &[], &[], &[], true) >= 130);
    }

    #[test]
    fn display_rows_float_waiting_above_unread_and_deduplicate() {
        let active = vec![
            HudActiveChatRow {
                conversation_id: "c_read".to_string(),
                ..Default::default()
            },
            HudActiveChatRow {
                conversation_id: "c_unread".to_string(),
                is_unread: true,
                ..Default::default()
            },
            HudActiveChatRow {
                conversation_id: "c_wait_active".to_string(),
                is_unread: true,
                is_waiting: true,
                ..Default::default()
            },
        ];
        let unread = vec![
            HudUnreadChatRow {
                conversation_id: "c_wait_old".to_string(),
                is_unread: true,
                is_waiting: true,
                ..Default::default()
            },
            HudUnreadChatRow {
                conversation_id: "c2".to_string(),
                is_unread: true,
                marked_as_unread: true,
                ..Default::default()
            },
        ];
        let waiting = vec![HudUnreadChatRow {
            conversation_id: "c_wait_old".to_string(),
            is_unread: true,
            is_waiting: true,
            ..Default::default()
        }];
        assert_eq!(count_display_chat_rows(&active, &unread, &waiting, &[]), 5);
        let rows = build_display_chat_rows(&active, &unread, &waiting, &[]);
        assert_eq!(rows[0].conversation_id, "c_wait_active");
        assert_eq!(rows[1].conversation_id, "c_wait_old");
        assert_eq!(rows[2].conversation_id, "c_unread");
        assert_eq!(rows[3].conversation_id, "c2");
        assert_eq!(rows[4].conversation_id, "c_read");
    }

    #[test]
    fn running_children_stay_hidden_until_expanded_inline() {
        let children: Vec<HudActiveChildChatRow> = (0..12)
            .map(|i| HudActiveChildChatRow {
                conversation_id: format!("ch-{i:02}"),
                agent_name: "self".to_string(),
                label: format!("Batch {i}"),
                model: "Gemini 2.5 Flash".to_string(),
                is_running: true,
                ..Default::default()
            })
            .collect();
        let active = vec![HudActiveChatRow {
            conversation_id: "parent-1".to_string(),
            label: "Align Context".to_string(),
            is_running: true,
            running_child_count: 12,
            running_children: children,
            ..Default::default()
        }];

        assert_eq!(count_display_chat_rows(&active, &[], &[], &[]), 1);
        let expanded_ids = vec!["parent-1".to_string()];
        assert_eq!(
            count_display_chat_rows(&active, &[], &[], &expanded_ids),
            13
        );
        assert_eq!(
            compute_active_chats_drawer_height(&active, &[], &[], &expanded_ids, false),
            ACTIVE_CHATS_HEADER_H
                + (MAX_VISIBLE_ACTIVE_CHAT_ROWS as i32) * ACTIVE_CHATS_ROW_H
                + ACTIVE_CHATS_BOTTOM_PAD
        );
    }
}
