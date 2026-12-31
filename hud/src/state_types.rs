//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/state_types.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable `serde` HUD wire DTOs (`HudSnapshotDto`, `HudAskDto`, `HudTodosSnapshotDto`, `HudTokenBurnDto`), shared runtime state (`HudRuntimeState`), and codename-free model badge formatting.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::sync, serde, serde_json
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Use `#[serde(default)]` and backward-compatible field aliases on all wire DTOs; never store or deserialize raw `ANTIGRAVITY_CSRF_TOKEN` nonces or OAuth secrets.
//!    - Never:     Never hardcode internal model codenames or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `HudRuntimeState` (`Arc<Mutex<HudRuntimeState>>`) and all HUD snapshot deserialization structs.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

pub const DEFAULT_SERVER_PORT: u16 = 4320;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudFocusDto {
    #[serde(default)]
    pub focus_text: String,
    #[serde(default)]
    pub focus_project: String,
    #[serde(default)]
    pub focus_started_ms: u64,
    #[serde(default)]
    pub focus_elapsed_mins: u64,
    #[serde(default)]
    pub main_project_id: String,
    #[serde(default)]
    pub main_project_name: String,
    #[serde(default)]
    pub recharge_active: bool,
    #[serde(default)]
    pub recharge_label: String,
    #[serde(default)]
    pub recharge_target_ms: u64,
    #[serde(default)]
    pub recharge_remaining_secs: i64,
    #[serde(default)]
    pub recharge_over_target: bool,
    #[serde(default)]
    pub auto_archive_done: bool,
    #[serde(default)]
    pub close_triage_enabled: bool,
    #[serde(default)]
    pub hud_enabled: bool,
    #[serde(default)]
    pub hud_minimized: bool,
    #[serde(default)]
    pub hud_pos_configured: bool,
    #[serde(default)]
    pub hud_x: i32,
    #[serde(default)]
    pub hud_y: i32,
}

impl Default for HudFocusDto {
    fn default() -> Self {
        Self {
            focus_text: String::new(),
            focus_project: String::new(),
            focus_started_ms: 0,
            focus_elapsed_mins: 0,
            main_project_id: String::new(),
            main_project_name: String::new(),
            recharge_active: false,
            recharge_label: String::new(),
            recharge_target_ms: 0,
            recharge_remaining_secs: 0,
            recharge_over_target: false,
            auto_archive_done: false,
            close_triage_enabled: false,
            hud_enabled: true,
            hud_minimized: false,
            hud_pos_configured: false,
            hud_x: 0,
            hud_y: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudTriageItemDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub status_code: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub age_label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudAskDto {
    pub ask_id: String,
    #[serde(default)]
    pub card_kind: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub proj_icon: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub option_a: String,
    #[serde(default)]
    pub option_b: String,
    #[serde(default)]
    pub recommendation: String,
    #[serde(default)]
    pub context_line: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub triage_items: Vec<HudTriageItemDto>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub live_waiting: bool,
}

impl HudAskDto {
    pub fn is_system_hygiene(&self) -> bool {
        self.card_kind == "system_hygiene" || self.ask_id == "sys-close-triage"
    }

    pub fn is_live_ask(&self) -> bool {
        !self.is_system_hygiene() && (self.card_kind == "live_ask" || self.live_waiting)
    }

    pub fn recommended_choice(&self) -> Option<&'static str> {
        let low = self.recommendation.trim().to_ascii_lowercase();
        if low.is_empty() {
            return None;
        }
        if low.starts_with("option a")
            || low == "a"
            || low.starts_with("a ")
            || low.starts_with("a:")
            || low.starts_with("a—")
            || low.starts_with("a-")
        {
            Some("a")
        } else if low.starts_with("option b")
            || low == "b"
            || low.starts_with("b ")
            || low.starts_with("b:")
            || low.starts_with("b—")
            || low.starts_with("b-")
        {
            Some("b")
        } else {
            None
        }
    }

    /// Extracts the human-readable `"why"` clause from `recommendation` (stripping leading `"Option A — "` boilerplate).
    pub fn recommendation_why(&self) -> Option<String> {
        let raw = self.recommendation.trim();
        if raw.is_empty() {
            return None;
        }
        let low = raw.to_ascii_lowercase();
        let rest = if low.starts_with("option a") || low.starts_with("option b") {
            &raw[8..]
        } else if (low.starts_with('a') || low.starts_with('b'))
            && raw
                .chars()
                .nth(1)
                .is_none_or(|c| matches!(c, ' ' | ':' | '-' | '—' | '–' | '.'))
        {
            &raw[1..]
        } else {
            return Some(raw.to_string());
        };
        let cleaned = rest
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '-' | '—' | '–' | '.' | ',' | '(' | ')')
            })
            .trim();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned.to_string())
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudTodoItemDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub top_focus: bool,
    #[serde(default)]
    pub source_kind: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub project_icon: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub line_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudTodosSnapshotDto {
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub todos_path: String,
    #[serde(default)]
    pub active_count: usize,
    #[serde(default = "default_todo_cap")]
    pub cap: usize,
    #[serde(default = "default_top_cap")]
    pub top_cap: usize,
    #[serde(default)]
    pub top_focus: Vec<HudTodoItemDto>,
    #[serde(default)]
    pub queue: Vec<HudTodoItemDto>,
    #[serde(default)]
    pub recent_done: Vec<HudTodoItemDto>,
}

const fn default_todo_cap() -> usize {
    20
}

const fn default_top_cap() -> usize {
    3
}

impl Default for HudTodosSnapshotDto {
    fn default() -> Self {
        Self {
            configured: false,
            todos_path: String::new(),
            active_count: 0,
            cap: 20,
            top_cap: 3,
            top_focus: Vec::new(),
            queue: Vec::new(),
            recent_done: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudBurn10mChildDto {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "is_carbon", alias = "is_frontier")]
    pub is_frontier: bool,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub weighted_tokens: u64,
    #[serde(default)]
    pub share_pct: f64,
    #[serde(default)]
    pub avg_context: u64,
    #[serde(default)]
    pub api_equiv_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudBurn10mBurnerDto {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "is_carbon", alias = "is_frontier")]
    pub is_frontier: bool,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub weighted_tokens: u64,
    #[serde(default)]
    pub share_pct: f64,
    #[serde(default)]
    pub avg_context: u64,
    #[serde(default)]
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
    #[serde(default)]
    pub subagents: Vec<HudBurn10mChildDto>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudTokenBurnDto {
    #[serde(default)]
    pub status: String,
    #[serde(default, rename = "active_carbon_count", alias = "active_frontier_count")]
    pub active_frontier_count: usize,
    #[serde(default, rename = "carbon_chat_cap", alias = "frontier_chat_cap")]
    pub frontier_chat_cap: usize,
    #[serde(default)]
    pub active_chats_10m: usize,
    #[serde(default)]
    pub active_window_mins: u64,
    #[serde(default)]
    pub active_chat_names: Vec<String>,
    #[serde(default, rename = "active_carbon_names", alias = "active_frontier_names")]
    pub active_frontier_names: Vec<String>,
    #[serde(default, rename = "carbon_24h_weight_pct", alias = "frontier_24h_weight_pct")]
    pub frontier_24h_weight_pct: f64,
    #[serde(default)]
    pub cache_hit_5h_pct: f64,
    #[serde(default)]
    pub turns_5h: u64,
    #[serde(default)]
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
    pub top_burners_10m: Vec<HudBurn10mBurnerDto>,
    #[serde(default)]
    pub generated_at_ms: u64,
}

impl HudTokenBurnDto {
    pub fn is_slot_alarm(&self) -> bool {
        matches!(
            self.status.as_str(),
            "RED_CARBON_ALARM" | "RED_FRONTIER_ALARM"
        )
    }

    pub fn is_slots_full(&self) -> bool {
        matches!(
            self.status.as_str(),
            "YELLOW_CARBON_FULL" | "YELLOW_FRONTIER_FULL"
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudSnapshotDto {
    #[serde(default)]
    pub server_port: u16,
    #[serde(default)]
    pub focus: HudFocusDto,
    #[serde(default)]
    pub asks: Vec<HudAskDto>,
    #[serde(default)]
    pub todos: HudTodosSnapshotDto,
    #[serde(default)]
    pub token_burn: Option<HudTokenBurnDto>,
    #[serde(default)]
    pub active_chats: Vec<HudActiveChatRow>,
    #[serde(default)]
    pub unread_count: usize,
    #[serde(default)]
    pub unread_chats: Vec<HudUnreadChatRow>,
    #[serde(default)]
    pub waiting_count: usize,
    #[serde(default)]
    pub waiting_chats: Vec<HudUnreadChatRow>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudUnreadChatRow {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(default)]
    pub marked_as_unread: bool,
    #[serde(default)]
    pub is_waiting: bool,
    #[serde(default)]
    pub last_user_view_time_ms: Option<i64>,
    #[serde(default)]
    pub last_modified_time_ms: Option<i64>,
    #[serde(default)]
    pub is_running: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudActiveChildChatRow {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub agent_name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "is_carbon", alias = "is_frontier")]
    pub is_frontier: bool,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub last_turn_age_secs: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HudActiveChatRow {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub spine_hex: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub last_turn_age_secs: u64,
    #[serde(default, rename = "is_carbon", alias = "is_frontier")]
    pub is_frontier: bool,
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
    #[serde(default)]
    pub running_children: Vec<HudActiveChildChatRow>,
}

#[derive(Debug, Clone)]
pub struct HudRuntimeState {
    pub connected: bool,
    pub snapshot: HudSnapshotDto,
    pub active_chats: Vec<HudActiveChatRow>,
    pub unread_chats: Vec<HudUnreadChatRow>,
    pub waiting_chats: Vec<HudUnreadChatRow>,
    pub last_feedback: String,
    pub feedback_until_tick: u64,
    pub pending_hud_pos: Option<(u64, i32, i32)>,
    pub pending_hud_minimized: Option<(u64, bool)>,
}

impl Default for HudRuntimeState {
    fn default() -> Self {
        Self {
            connected: false,
            snapshot: HudSnapshotDto {
                server_port: DEFAULT_SERVER_PORT,
                ..HudSnapshotDto::default()
            },
            active_chats: Vec::new(),
            unread_chats: Vec::new(),
            waiting_chats: Vec::new(),
            last_feedback: String::new(),
            feedback_until_tick: 0,
            pending_hud_pos: None,
            pending_hud_minimized: None,
        }
    }
}

pub type SharedHudState = Arc<Mutex<HudRuntimeState>>;

/// Formats a concise HUD badge label from a runtime model identifier without hardcoding internal model codenames.
pub fn short_model_label(model: &str, is_frontier: bool) -> String {
    let trimmed = model.trim();
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("pending") {
        return "Pending".to_string();
    }
    if low.contains("opus") {
        return "Opus".to_string();
    }
    if low.contains("sonnet") {
        return "Sonnet".to_string();
    }
    if low.contains("haiku") {
        return "Haiku".to_string();
    }
    if low.contains("flash") {
        return "Flash".to_string();
    }
    if low.contains("pro") {
        return "Pro".to_string();
    }
    if trimmed.is_empty() {
        return if is_frontier {
            "Frontier".to_string()
        } else {
            "Model".to_string()
        };
    }

    let base = trimmed.split('(').next().unwrap_or(trimmed).trim();
    let meaningful: Vec<&str> = base
        .split_whitespace()
        .filter(|tok| {
            let t = tok.to_ascii_lowercase();
            !matches!(t.as_str(), "gemini" | "claude" | "gpt" | "model")
                && !tok.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
        .collect();
    if let Some(&first) = meaningful.first() {
        first.to_string()
    } else {
        base.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_dto_default_and_short_model_label_stay_clean() {
        let d = HudFocusDto::default();
        assert!(d.hud_enabled);
        assert!(!d.hud_pos_configured);
        assert_eq!((d.hud_x, d.hud_y), (0, 0));

        assert_eq!(short_model_label("Pending", false), "Pending");
        assert_eq!(short_model_label("Gemini 2.5 Pro", true), "Pro");
        assert_eq!(short_model_label("Gemini 2.5 Flash", false), "Flash");
        assert_eq!(short_model_label("Claude 4.5 Opus", true), "Opus");
        assert_eq!(short_model_label("", true), "Frontier");
        assert_eq!(short_model_label("", false), "Model");
    }
}
