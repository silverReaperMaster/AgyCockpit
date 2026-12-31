//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/bar_paint.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable top-level Desktop North-Star HUD frame painter (`paint_hud_frame`), minimized compact pill, right-to-left pill strip (`⚙`, `—`, `Todos`, `Active`, `Waiting`, `Unread`, `10m`), and child card/drawer dispatch.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    crate::{active_chats_drawer, ask_card_paint, burn_10m_drawer, canvas, hud_actions, hygiene_card_paint, layout, sse_client, state_types, todo_drawer}
//!    - Prohibits: platform::*, windows crate, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Anchor the left title strictly on `"AgyCockpit"` (never leaking unlabeled `#1` todos), surface the Todos cap warning only at `>= 80%`, and render exclusively through `HudPainter`.
//!    - Never:     Never hardcode internal model codenames or use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `paint_hud_frame`, `format_hud_bar_title`, and `format_todos_pill`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use crate::active_chats_drawer::paint_active_chats_drawer;
use crate::ask_card_paint::{
    AskCardUiState, compute_ask_card_height, paint_live_or_parked_ask_card, resolve_ask_chat_topic,
};
use crate::burn_10m_drawer::{BURN_10M_PILL_W, paint_burn_10m_drawer, paint_burn_10m_pill};
use crate::canvas::{HudPainter, Rect, Rgba, TextAlign, TextStyle, TextVAlign};
use crate::hud_actions::{HudAction, HudHitBox, TodoDrawerState};
use crate::hygiene_card_paint::paint_hygiene_triage_card;
use crate::layout::{ActiveDrawer, COLLAPSED_HEIGHT, FlexRowRight, SHADOW_PAD};
use crate::sse_client::current_server_port;
use crate::state_types::{HudAskDto, HudRuntimeState};
use crate::todo_drawer::paint_todo_drawer;

#[allow(clippy::too_many_arguments)]
pub fn paint_hud_frame(
    canvas: &dyn HudPainter,
    client: Rect,
    state_snap: &HudRuntimeState,
    minimized: bool,
    drawer: TodoDrawerState,
    selected_active_chat: Option<&str>,
    expanded_active_children: &[String],
    ask_ui: &AskCardUiState,
    hover_idx: Option<usize>,
) -> Vec<HudHitBox> {
    let win_w = (client.right - client.left).max(1);
    let win_h = (client.bottom - client.top).max(1);
    let ox = SHADOW_PAD;
    let oy = SHADOW_PAD;
    let w = (win_w - SHADOW_PAD * 2).max(1);
    let h = (win_h - SHADOW_PAD * 2).max(1);
    let mut new_hits: Vec<HudHitBox> = Vec::new();
    let fallback_sky = Rgba::from_u8(56, 189, 248, 1.0);

    let top_ask: Option<&HudAskDto> = state_snap.snapshot.asks.first();
    let border_col = if let Some(a) = top_ask {
        if a.is_system_hygiene() {
            Rgba::from_u8(20, 184, 166, 0.82)
        } else if a.is_live_ask() {
            Rgba::from_u8(56, 189, 248, 0.85)
        } else {
            Rgba::from_u8(245, 158, 11, 0.82)
        }
    } else if drawer.is_open() {
        Rgba::from_u8(56, 189, 248, 0.78)
    } else {
        Rgba::from_u8(148, 163, 184, 0.24)
    };

    let spine_col = top_ask
        .map(|a| {
            if a.is_system_hygiene() {
                Rgba::from_u8(20, 184, 166, 0.98)
            } else {
                Rgba::from_hex(&a.spine_hex, fallback_sky, 0.98)
            }
        })
        .unwrap_or_else(|| Rgba::from_u8(56, 189, 248, 0.95));

    let card_rc = Rect {
        left: ox,
        top: oy,
        right: ox + w,
        bottom: oy + h,
    };
    let card_radius = if minimized || (!drawer.is_open() && top_ask.is_none()) {
        11.0
    } else {
        12.0
    };
    let glass_bg = if !minimized && (top_ask.is_some() || drawer.is_open()) {
        Rgba::from_u8(9, 14, 24, 0.975)
    } else {
        Rgba::from_u8(11, 16, 26, 0.94)
    };
    canvas.draw_glass_card(card_rc, card_radius, glass_bg, border_col, spine_col);
    canvas.draw_grip_dots(ox + 10, oy + 12, Rgba::from_u8(148, 163, 184, 0.55));

    let waiting_n = state_snap
        .snapshot
        .waiting_count
        .max(state_snap.waiting_chats.len());
    let unread_fyi_n = state_snap
        .unread_chats
        .iter()
        .filter(|u| u.is_unread && !u.is_waiting)
        .count();

    if minimized {
        let c_short = match &state_snap.snapshot.token_burn {
            Some(b) => {
                let cap = if b.frontier_chat_cap == 0 {
                    2
                } else {
                    b.frontier_chat_cap
                };
                let act = b.active_chats_10m.max(b.active_frontier_count);
                if b.is_slot_alarm() {
                    format!("A:{act} • !F:{}/{}", b.active_frontier_count, cap)
                } else if waiting_n > 0 {
                    format!("? {waiting_n} Wait • A:{act}")
                } else if unread_fyi_n > 0 {
                    format!("{unread_fyi_n} Unread • A:{act}")
                } else {
                    format!("A:{act} • F:{}/{}", b.active_frontier_count, cap)
                }
            }
            None if waiting_n > 0 => format!("? {waiting_n} Wait"),
            None if unread_fyi_n > 0 => format!("{unread_fyi_n} Unread"),
            None => "A:… • F:…".to_string(),
        };
        let (dot_col, mini_fg, mini_lbl) = if !state_snap.last_feedback.is_empty() {
            (
                Rgba::from_u8(74, 222, 128, 1.0),
                Rgba::from_u8(74, 222, 128, 1.0),
                state_snap.last_feedback.clone(),
            )
        } else if !state_snap.connected {
            (
                Rgba::from_u8(251, 191, 36, 1.0),
                Rgba::from_u8(251, 191, 36, 1.0),
                format!("HUD :{}…", current_server_port()),
            )
        } else if let Some(a) = top_ask {
            let fg = if a.is_live_ask() {
                Rgba::from_u8(125, 211, 252, 1.0)
            } else {
                Rgba::from_u8(253, 230, 138, 1.0)
            };
            let n = state_snap.snapshot.asks.len();
            let noun = if n == 1 { "Ask" } else { "Asks" };
            let prefix = if a.is_live_ask() { "⚡ " } else { "" };
            (spine_col, fg, format!("{prefix}{n} {noun} waiting"))
        } else if waiting_n > 0 {
            (
                Rgba::from_u8(251, 191, 36, 1.0),
                Rgba::from_u8(253, 230, 138, 1.0),
                c_short,
            )
        } else {
            let dot = if state_snap
                .snapshot
                .token_burn
                .as_ref()
                .is_some_and(|b| b.is_slot_alarm())
            {
                Rgba::from_u8(239, 68, 68, 1.0)
            } else {
                Rgba::from_u8(56, 189, 248, 1.0)
            };
            (dot, Rgba::from_u8(203, 213, 225, 1.0), c_short)
        };

        canvas.draw_glow_dot((ox + 24) as f32, (oy + 17) as f32, 3.8, dot_col);
        canvas.draw_text(
            Rect {
                left: ox + 34,
                top: oy,
                right: ox + 150,
                bottom: oy + COLLAPSED_HEIGHT,
            },
            &mini_lbl,
            TextStyle::Bold,
            mini_fg,
            TextAlign::Left,
            TextVAlign::Center,
            false,
            true,
        );

        let idx_exp = new_hits.len();
        let rc_exp = Rect {
            left: ox + 154,
            top: oy + 5,
            right: ox + w - 6,
            bottom: oy + 29,
        };
        new_hits.push(HudHitBox {
            rect: rc_exp,
            action: HudAction::ToggleMiniBar,
        });
        canvas.draw_pill_btn(
            rc_exp,
            "□",
            if hover_idx == Some(idx_exp) {
                Rgba::from_u8(30, 58, 95, 0.95)
            } else {
                Rgba::from_u8(20, 30, 48, 0.82)
            },
            if top_ask.is_some() || hover_idx == Some(idx_exp) {
                Rgba::from_u8(56, 189, 248, 0.90)
            } else {
                Rgba::from_u8(71, 85, 105, 0.65)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
            TextStyle::Bold,
        );
        return new_hits;
    }

    let mut top_row = FlexRowRight::new(ox + w - 6, oy + 5, oy + 29, 6);

    let idx_menu = new_hits.len();
    let rc_menu = top_row.take(28);
    new_hits.push(HudHitBox {
        rect: rc_menu,
        action: HudAction::OpenHudMenu,
    });
    canvas.draw_pill_btn(
        rc_menu,
        "⚙",
        if hover_idx == Some(idx_menu) {
            Rgba::from_u8(51, 65, 85, 0.92)
        } else {
            Rgba::from_u8(20, 28, 42, 0.72)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(186, 230, 253, 1.0),
        TextStyle::Bold,
    );

    let idx_hide = new_hits.len();
    let rc_hide = top_row.take(28);
    new_hits.push(HudHitBox {
        rect: rc_hide,
        action: HudAction::ToggleMiniBar,
    });
    canvas.draw_pill_btn(
        rc_hide,
        "—",
        if hover_idx == Some(idx_hide) {
            Rgba::from_u8(51, 65, 85, 0.92)
        } else {
            Rgba::from_u8(20, 28, 42, 0.72)
        },
        Rgba::from_u8(71, 85, 105, 0.55),
        Rgba::from_u8(148, 163, 184, 1.0),
        TextStyle::Bold,
    );

    let td = &state_snap.snapshot.todos;
    let todos_open = drawer.active == ActiveDrawer::Todos;
    let chevron = if todos_open { "▴" } else { "▾" };
    let (todos_lbl, todos_w, todos_near_cap) = format_todos_pill(td.active_count, td.cap, chevron);
    let idx_todos = new_hits.len();
    let rc_todos = top_row.take(todos_w);
    new_hits.push(HudHitBox {
        rect: rc_todos,
        action: HudAction::ToggleTodoDrawer,
    });
    let (todos_bg, todos_border, todos_fg) = if todos_open {
        (
            Rgba::from_u8(23, 54, 90, 0.95),
            if todos_near_cap {
                Rgba::from_u8(245, 158, 11, 0.92)
            } else {
                Rgba::from_u8(56, 189, 248, 0.95)
            },
            Rgba::from_u8(224, 242, 254, 1.0),
        )
    } else if todos_near_cap {
        (
            if hover_idx == Some(idx_todos) {
                Rgba::from_u8(68, 50, 18, 0.94)
            } else {
                Rgba::from_u8(54, 40, 14, 0.90)
            },
            Rgba::from_u8(245, 158, 11, 0.92),
            Rgba::from_u8(253, 230, 138, 1.0),
        )
    } else {
        (
            if hover_idx == Some(idx_todos) {
                Rgba::from_u8(32, 46, 70, 0.90)
            } else {
                Rgba::from_u8(20, 29, 46, 0.78)
            },
            Rgba::from_u8(71, 85, 105, 0.62),
            Rgba::from_u8(203, 213, 225, 1.0),
        )
    };
    canvas.draw_pill_btn(
        rc_todos,
        &todos_lbl,
        todos_bg,
        todos_border,
        todos_fg,
        TextStyle::Bold,
    );

    let chats_open = drawer.active == ActiveDrawer::ActiveChats;
    let chats_chev = if chats_open { "▴" } else { "▾" };
    let (burn_lbl, burn_bg, burn_border, burn_fg) = match &state_snap.snapshot.token_burn {
        Some(b) => {
            let act = b
                .active_chats_10m
                .max(b.active_frontier_count)
                .max(state_snap.active_chats.len());
            if b.is_slot_alarm() {
                (
                    format!("! {act} Active {chats_chev}"),
                    Rgba::from_u8(88, 22, 28, 0.92),
                    Rgba::from_u8(239, 68, 68, 0.95),
                    Rgba::from_u8(254, 226, 226, 1.0),
                )
            } else if b.is_slots_full() {
                (
                    format!("{act} Active {chats_chev}"),
                    Rgba::from_u8(54, 40, 14, 0.90),
                    Rgba::from_u8(245, 158, 11, 0.92),
                    Rgba::from_u8(253, 230, 138, 1.0),
                )
            } else {
                (
                    format!("{act} Active {chats_chev}"),
                    Rgba::from_u8(16, 46, 32, 0.88),
                    Rgba::from_u8(34, 197, 94, 0.85),
                    Rgba::from_u8(187, 247, 208, 1.0),
                )
            }
        }
        None => (
            format!("… Active {chats_chev}"),
            Rgba::from_u8(20, 28, 42, 0.78),
            Rgba::from_u8(71, 85, 105, 0.55),
            Rgba::from_u8(148, 163, 184, 1.0),
        ),
    };
    let idx_burn = new_hits.len();
    let rc_burn = top_row.take(96);
    new_hits.push(HudHitBox {
        rect: rc_burn,
        action: HudAction::ToggleActiveChatsDrawer,
    });
    canvas.draw_pill_btn(
        rc_burn,
        &burn_lbl,
        if chats_open {
            Rgba::from_u8(23, 54, 90, 0.95)
        } else if hover_idx == Some(idx_burn) {
            Rgba::from_u8(36, 48, 70, 0.92)
        } else {
            burn_bg
        },
        if chats_open {
            Rgba::from_u8(56, 189, 248, 0.95)
        } else {
            burn_border
        },
        if chats_open {
            Rgba::from_u8(224, 242, 254, 1.0)
        } else {
            burn_fg
        },
        TextStyle::Bold,
    );

    if waiting_n > 0 {
        let wait_lbl = format!("   {waiting_n} Waiting");
        let wait_w = if waiting_n >= 100 {
            106
        } else if waiting_n >= 10 {
            98
        } else {
            90
        };
        let idx_wait = new_hits.len();
        let rc_wait = top_row.take(wait_w);
        new_hits.push(HudHitBox {
            rect: rc_wait,
            action: HudAction::OpenWaitingChats,
        });
        canvas.draw_pill_btn(
            rc_wait,
            &wait_lbl,
            if hover_idx == Some(idx_wait) {
                Rgba::from_u8(146, 64, 14, 0.98)
            } else if chats_open {
                Rgba::from_u8(133, 77, 14, 0.96)
            } else {
                Rgba::from_u8(120, 53, 15, 0.95)
            },
            Rgba::from_u8(251, 191, 36, 0.98),
            Rgba::from_u8(254, 243, 199, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot(
            (rc_wait.left + 12) as f32,
            (rc_wait.top + rc_wait.bottom) as f32 * 0.5,
            3.2,
            Rgba::from_u8(251, 191, 36, 1.0),
        );
    }

    if unread_fyi_n > 0 {
        let unread_lbl = format!("   {unread_fyi_n} Unread");
        let unread_w = if unread_fyi_n >= 100 {
            98
        } else if unread_fyi_n >= 10 {
            92
        } else {
            84
        };
        let idx_unread = new_hits.len();
        let rc_unread = top_row.take(unread_w);
        new_hits.push(HudHitBox {
            rect: rc_unread,
            action: HudAction::OpenUnreadChats,
        });
        canvas.draw_pill_btn(
            rc_unread,
            &unread_lbl,
            if hover_idx == Some(idx_unread) {
                Rgba::from_u8(2, 132, 199, 0.96)
            } else if chats_open {
                Rgba::from_u8(3, 105, 161, 0.96)
            } else {
                Rgba::from_u8(14, 74, 126, 0.94)
            },
            Rgba::from_u8(125, 211, 252, 0.96),
            Rgba::from_u8(240, 249, 255, 1.0),
            TextStyle::Bold,
        );
        canvas.draw_glow_dot(
            (rc_unread.left + 12) as f32,
            (rc_unread.top + rc_unread.bottom) as f32 * 0.5,
            3.1,
            Rgba::from_u8(125, 211, 252, 1.0),
        );
    }

    let burn_10m_open = drawer.active == ActiveDrawer::Burn10m;
    let idx_burn_10m = new_hits.len();
    let rc_burn_10m = top_row.take(BURN_10M_PILL_W);
    new_hits.push(HudHitBox {
        rect: rc_burn_10m,
        action: HudAction::ToggleBurn10mDrawer,
    });
    paint_burn_10m_pill(
        canvas,
        rc_burn_10m,
        state_snap.snapshot.token_burn.as_ref(),
        burn_10m_open,
        hover_idx == Some(idx_burn_10m),
    );

    if !state_snap.snapshot.focus.focus_text.trim().is_empty() {
        let idx_cf = new_hits.len();
        let rc_cf = top_row.take(64);
        new_hits.push(HudHitBox {
            rect: rc_cf,
            action: HudAction::ClearFocus,
        });
        canvas.draw_pill_btn(
            rc_cf,
            "× Focus",
            if hover_idx == Some(idx_cf) {
                Rgba::from_u8(62, 34, 46, 0.92)
            } else {
                Rgba::from_u8(20, 28, 42, 0.72)
            },
            if hover_idx == Some(idx_cf) {
                Rgba::from_u8(244, 63, 94, 0.75)
            } else {
                Rgba::from_u8(71, 85, 105, 0.55)
            },
            Rgba::from_u8(203, 213, 225, 1.0),
            TextStyle::Small,
        );
    }

    let (left_dot_col, left_label) =
        format_hud_bar_title(state_snap, top_ask, current_server_port());
    let left_fg = if !state_snap.last_feedback.is_empty() {
        Rgba::from_u8(74, 222, 128, 1.0)
    } else if !state_snap.connected {
        Rgba::from_u8(251, 191, 36, 1.0)
    } else {
        Rgba::from_u8(241, 245, 249, 0.98)
    };
    let left_max_x = top_row.remaining_right() - 4;
    let text_left = if let Some(dot_c) = left_dot_col {
        canvas.draw_glow_dot((ox + 26) as f32, (oy + 17) as f32, 3.8, dot_c);
        ox + 37
    } else {
        ox + 22
    };
    canvas.draw_text(
        Rect {
            left: text_left,
            top: oy,
            right: left_max_x,
            bottom: oy + COLLAPSED_HEIGHT,
        },
        &left_label,
        TextStyle::Bold,
        left_fg,
        TextAlign::Left,
        TextVAlign::Center,
        false,
        true,
    );

    let mut drawer_top = oy + COLLAPSED_HEIGHT;
    if let Some(ask) = top_ask {
        let card_h = compute_ask_card_height(ask, ask_ui, w);
        if ask.is_system_hygiene() {
            paint_hygiene_triage_card(
                canvas,
                ox,
                w,
                drawer_top,
                card_h,
                ask,
                state_snap.snapshot.asks.len(),
                ask_ui,
                hover_idx,
                &mut new_hits,
            );
        } else {
            let chat_topic = resolve_ask_chat_topic(state_snap, ask);
            paint_live_or_parked_ask_card(
                canvas,
                ox,
                w,
                drawer_top,
                card_h,
                ask,
                chat_topic.as_deref(),
                state_snap.snapshot.asks.len(),
                ask_ui,
                hover_idx,
                &mut new_hits,
            );
        }
        drawer_top += card_h;
    }

    match drawer.active {
        ActiveDrawer::Todos => {
            paint_todo_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                &state_snap.snapshot.todos,
                drawer,
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::ActiveChats => {
            paint_active_chats_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                &state_snap.active_chats,
                &state_snap.unread_chats,
                &state_snap.waiting_chats,
                waiting_n,
                state_snap.snapshot.token_burn.as_ref(),
                &state_snap.snapshot.focus.main_project_id,
                &state_snap.snapshot.focus.main_project_name,
                drawer.active_chats_scroll,
                drawer.active_window_dropdown_open,
                selected_active_chat,
                expanded_active_children,
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::Burn10m => {
            paint_burn_10m_drawer(
                canvas,
                ox,
                w,
                drawer_top,
                state_snap.snapshot.token_burn.as_ref(),
                hover_idx,
                &mut new_hits,
            );
        }
        ActiveDrawer::None => {}
    }

    new_hits
}

/// Formats the Monitor-2 HUD left title anchored on `"AgyCockpit"`.
fn format_hud_bar_title(
    state_snap: &HudRuntimeState,
    top_ask: Option<&HudAskDto>,
    port: u16,
) -> (Option<Rgba>, String) {
    if !state_snap.last_feedback.is_empty() {
        return (None, state_snap.last_feedback.clone());
    }
    if !state_snap.connected {
        return (
            Some(Rgba::from_u8(251, 191, 36, 1.0)),
            format!("AgyCockpit  •  Connecting :{port}…"),
        );
    }
    if let Some(a) = top_ask {
        if a.is_system_hygiene() {
            let cnt = a.triage_items.len();
            let label = if cnt > 0 {
                format!("AgyCockpit  •  Sidebar Hygiene ({cnt} idle ready)")
            } else {
                "AgyCockpit  •  Sidebar Hygiene ready".to_string()
            };
            return (Some(Rgba::from_u8(20, 184, 166, 1.0)), label);
        }
        let extra_n = state_snap.snapshot.asks.len().saturating_sub(1);
        let queue_suffix = if extra_n > 0 {
            format!(" (+{extra_n})")
        } else {
            String::new()
        };
        if a.is_live_ask() {
            return (
                Some(Rgba::from_hex(
                    &a.spine_hex,
                    Rgba::from_u8(56, 189, 248, 1.0),
                    1.0,
                )),
                format!(
                    "AgyCockpit  •  ⚡ {} awaiting A / B{queue_suffix}",
                    a.project
                ),
            );
        }
        return (
            Some(Rgba::from_u8(245, 158, 11, 1.0)),
            format!("AgyCockpit  •  {} parked ask{queue_suffix}", a.project),
        );
    }
    let focus_txt = state_snap.snapshot.focus.focus_text.trim();
    if !focus_txt.is_empty() {
        return (
            Some(Rgba::from_u8(56, 189, 248, 1.0)),
            format!(
                "AgyCockpit  •  🎯 {focus_txt} ({}m)",
                state_snap.snapshot.focus.focus_elapsed_mins
            ),
        );
    }
    let main_proj = state_snap.snapshot.focus.main_project_name.trim();
    if !main_proj.is_empty() {
        return (
            Some(Rgba::from_u8(56, 189, 248, 1.0)),
            format!("AgyCockpit  •  {main_proj}"),
        );
    }
    (
        Some(Rgba::from_u8(56, 189, 248, 1.0)),
        "AgyCockpit".to_string(),
    )
}

fn format_todos_pill(active_count: usize, cap: usize, chevron: &str) -> (String, i32, bool) {
    let eff_cap = if cap == 0 { 20 } else { cap };
    let near_cap = active_count.saturating_mul(5) >= eff_cap.saturating_mul(4);
    if near_cap {
        (
            format!("Todos {active_count} · cap {eff_cap} {chevron}"),
            142,
            true,
        )
    } else {
        (format!("Todos {active_count} {chevron}"), 94, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_types::HudTodoItemDto;

    #[test]
    fn todos_pill_surfaces_cap_only_near_limit() {
        assert_eq!(
            format_todos_pill(10, 20, "▾"),
            ("Todos 10 ▾".to_string(), 94, false)
        );
        assert_eq!(
            format_todos_pill(15, 20, "▴"),
            ("Todos 15 ▴".to_string(), 94, false)
        );
        assert_eq!(
            format_todos_pill(16, 20, "▾"),
            ("Todos 16 · cap 20 ▾".to_string(), 142, true)
        );
        assert_eq!(
            format_todos_pill(20, 0, "▾"),
            ("Todos 20 · cap 20 ▾".to_string(), 142, true)
        );
    }

    #[test]
    fn bar_title_stays_fixed_on_agycockpit_and_ignores_top_todo() {
        let mut st = HudRuntimeState {
            connected: true,
            ..HudRuntimeState::default()
        };
        st.snapshot.todos.top_focus.push(HudTodoItemDto {
            id: "t1".to_string(),
            text: "Secret unlabeled todo".to_string(),
            ..Default::default()
        });
        assert_eq!(format_hud_bar_title(&st, None, 4320).1, "AgyCockpit");

        st.snapshot.focus.main_project_name = "VectorCore".to_string();
        assert_eq!(
            format_hud_bar_title(&st, None, 4320).1,
            "AgyCockpit  •  VectorCore"
        );

        st.snapshot.focus.focus_text = "Fix layout".to_string();
        st.snapshot.focus.focus_elapsed_mins = 12;
        assert_eq!(
            format_hud_bar_title(&st, None, 4320).1,
            "AgyCockpit  •  🎯 Fix layout (12m)"
        );

        let live_ask = HudAskDto {
            ask_id: "ask-1".to_string(),
            card_kind: "live_ask".to_string(),
            status: "pending".to_string(),
            project: "SpecGraph".to_string(),
            ..Default::default()
        };
        st.snapshot.asks.push(live_ask.clone());
        assert_eq!(
            format_hud_bar_title(&st, Some(&live_ask), 4320).1,
            "AgyCockpit  •  ⚡ SpecGraph awaiting A / B"
        );
        st.snapshot.asks.push(live_ask.clone());
        assert_eq!(
            format_hud_bar_title(&st, Some(&live_ask), 4320).1,
            "AgyCockpit  •  ⚡ SpecGraph awaiting A / B (+1)"
        );
    }
}
