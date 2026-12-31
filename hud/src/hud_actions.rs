//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/hud_actions.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable HUD hit-test action vocabulary (`HudAction`, `HudHitBox`), drawer filter state (`TodoDrawerFilter`, `TodoDrawerState`), and action-to-tooltip copy mapping.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    crate::canvas::Rect, crate::layout::ActiveDrawer
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep every UI interaction represented as a pure `HudAction` value paired with a `Rect` hitbox so hit-testing and tooltip hints stay 100% OS-agnostic.
//!    - Never:     Never embed raw OS window handles or FFI callbacks inside `HudAction` or `HudHitBox`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `TodoDrawerFilter`, `TodoDrawerState`, `HudAction`, `HudHitBox`, and `tooltip_for_action`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use crate::canvas::Rect;
use crate::layout::ActiveDrawer;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TodoDrawerFilter {
    #[default]
    All,
    Top,
    Queue,
    Done,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TodoDrawerState {
    pub active: ActiveDrawer,
    pub filter: TodoDrawerFilter,
    pub scroll: usize,
    pub active_chats_scroll: usize,
    pub active_window_dropdown_open: bool,
}

impl TodoDrawerState {
    pub fn is_open(self) -> bool {
        self.active.is_open()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HudAction {
    ToggleActiveChatsDrawer,
    OpenWaitingChats,
    OpenUnreadChats,
    ToggleBurn10mDrawer,
    SelectActiveChat(String),
    ToggleActiveChatChildren(String),
    ScrollActiveChats(i32),
    ToggleActiveWindowDropdown,
    SetActiveChatsWindow(u64),
    CloseDrawer,
    ToggleTodoDrawer,
    SetTodoFilter(TodoDrawerFilter),
    ScrollTodos(i32),
    ToggleTodoItem(String),
    CopyTodoText(String),
    PromoteTodoItem(String),
    DropTodoItem(String),
    ClearDoneTodos,
    LockFocusTodo(String, String),
    ClearFocus,
    OpenSpark,
    OpenHudMenu,
    ToggleMiniBar,
    ToggleAskExpand,
    ToggleTriageItem(String),
    CloseSelectedTriage(Vec<String>),
    ResolveAsk(String, &'static str, bool),
}

#[derive(Debug, Clone)]
pub struct HudHitBox {
    pub rect: Rect,
    pub action: HudAction,
}

/// Single source of truth mapping HUD hit-box actions to concise hover hints.
pub fn tooltip_for_action(act: &HudAction) -> &'static str {
    match act {
        HudAction::ToggleMiniBar => "Collapse / expand HUD compact pill",
        HudAction::OpenHudMenu => "Settings, monitor placement & Quit HUD (or right-click bar)",
        HudAction::ClearFocus => "Clear pinned North-Star Focus",
        HudAction::ToggleTodoDrawer => "Focus Queue (TODOS.md)",
        HudAction::ToggleActiveChatsDrawer => "Active chats & Main Project priority",
        HudAction::OpenWaitingChats => {
            "Chats waiting on your answer — auto-clears when you reply"
        }
        HudAction::OpenUnreadChats => {
            "Unread chats — clears automatically when read in Antigravity"
        }
        HudAction::ToggleBurn10mDrawer => "10-minute token burn & subagent tree",
        HudAction::OpenSpark => "Quick-add a todo to TODOS.md (Enter saves)",
        HudAction::ToggleAskExpand => "Click to expand / collapse details",
        HudAction::ResolveAsk(_, "a", true) => {
            "Close & archive eligible idle chats (1-chat floor safe)"
        }
        HudAction::ResolveAsk(_, "b", true) => "Snooze close-triage prompt for 4 hours",
        HudAction::ResolveAsk(_, "a", false) => "Choose Option A and resume agent",
        HudAction::ResolveAsk(_, "b", false) => "Choose Option B and resume agent",
        HudAction::ResolveAsk(_, "park", false) => "Park ask in Attention Radar for later",
        HudAction::ResolveAsk(_, "dismiss", false) => "Dismiss parked ask",
        HudAction::ResolveAsk(_, _, _) => "Respond to ask card",
        HudAction::ToggleTriageItem(_) => "Include / exclude thread from batch close",
        HudAction::CloseSelectedTriage(_) => "Close & archive checked threads",
        HudAction::ToggleTodoItem(_) => "Toggle checkbox (synced <2ms to TODOS.md)",
        HudAction::CopyTodoText(_) => "Click to copy todo text to clipboard",
        HudAction::PromoteTodoItem(_) => "Toggle Top 3 Focus priority",
        HudAction::DropTodoItem(_) => "Drop todo item",
        HudAction::ClearDoneTodos => "Clear completed items (2-click confirm)",
        HudAction::LockFocusTodo(_, _) => "Lock as North-Star Focus Anchor",
        HudAction::SelectActiveChat(_) => "Select / highlight chat row",
        HudAction::ToggleActiveChatChildren(_) => "Show / hide running child subagents",
        HudAction::ToggleActiveWindowDropdown => "Switch Active Chats window (10m / 1h / 4h)",
        HudAction::SetActiveChatsWindow(_) => "Set Active Chats display window",
        HudAction::SetTodoFilter(_) => "Filter todo list",
        HudAction::CloseDrawer => "Close drawer",
        HudAction::ScrollActiveChats(_) | HudAction::ScrollTodos(_) => "Scroll rows",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_mapping_returns_non_empty_copy_for_core_actions() {
        assert!(!tooltip_for_action(&HudAction::ToggleTodoDrawer).is_empty());
        assert!(!tooltip_for_action(&HudAction::OpenWaitingChats).is_empty());
        assert!(
            tooltip_for_action(&HudAction::ResolveAsk("id".to_string(), "a", false))
                .contains("Option A")
        );
    }
}
