//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_asks.rs
//!
//! 1. RESPONSIBILITY:
//!    - Async Tokio `oneshot` `ask_architect` Option A/B broker, Fire-First L1 priority card sorter, and parked/system-hygiene card resolver.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `AskResolutionSignal`, `AskArchitectRequest`, `AskTriageItem`, `AskArchitectCard`, `AskResolveRequest`, `AskArchitectOutcome`, `list_cockpit_asks`, `open_ask_architect`, `park_ask_on_timeout`, `resolve_cockpit_ask`, and `ask_architect_async`.
//!    - Excludes: Focus Anchor, Recharge Timer, and HUD child process lifecycle (`agy_cockpit.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Await `oneshot::Receiver` directly on async Tokio tasks (clamped `2..=300 s`) without occupying blocking thread-pool slots, auto-parking unanswered forks cleanly on timeout.
//!    - Sort `live_ask` cards strictly ahead of `parked_ask` and `system_hygiene` (`sys-close-triage`) cards.
//! 4. DATA & MUTABILITY:
//!    - Persists card metadata in `cockpit.db::cockpit_asks` while holding live in-flight `oneshot::Sender`s in `AgyCockpitHub::inner.waiters`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `ask_architect_oneshot_resolves_same_turn_and_parks_on_timeout` async tests.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::oneshot;

use crate::agy_cockpit::now_ms;
use crate::store::CockpitStore;

static ASK_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct AskResolutionSignal {
    pub status: String,
    pub choice: String,
    pub note: String,
}

/// Incoming MCP / REST request from an agent or client calling `ask_architect`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskArchitectRequest {
    pub project: String,
    pub question: String,
    pub option_a: String,
    pub option_b: String,
    #[serde(default)]
    pub recommendation: String,
    #[serde(default)]
    pub context_line: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Structured sidebar close-triage candidate embedded in `sys-close-triage` cards so the Desktop HUD can paint native RGB project dots and per-row checkboxes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskTriageItem {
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

/// Persisted / live `ask_architect` card rendered in Attention Radar and expanded on Desktop HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskArchitectCard {
    pub ask_id: String,
    /// `"live_ask" | "parked_ask" | "system_hygiene"`
    #[serde(default)]
    pub card_kind: String,
    pub project: String,
    pub proj_icon: String,
    pub spine_hex: String,
    pub conversation_id: String,
    pub question: String,
    pub option_a: String,
    pub option_b: String,
    pub recommendation: String,
    pub context_line: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub triage_items: Vec<AskTriageItem>,
    /// `"pending" | "parked" | "answered" | "dismissed"`
    pub status: String,
    pub choice: String,
    pub note: String,
    pub live_waiting: bool,
    pub created_at_ms: u64,
    pub resolved_at_ms: u64,
}

/// Resolution request posted when the architect clicks `[Option A]`, `[Option B]`, `[Park]`, or `[Dismiss]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskResolveRequest {
    pub ask_id: String,
    /// `"a" | "b" | "park" | "dismiss"`
    pub choice: String,
    #[serde(default)]
    pub note: String,
}

/// Structured tool result returned to the caller of `ask_architect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskArchitectOutcome {
    pub ask_id: String,
    /// `"answered" | "parked" | "dismissed"`
    pub status: String,
    /// `"a" | "b" | ""`
    pub choice: String,
    pub option_chosen: String,
    pub note: String,
}

fn normalize_ask_details(raw: &str) -> String {
    raw.replace("\\r\\n", "\n")
        .replace("\\n", "\n")
        .replace("\r\n", "\n")
        .trim()
        .chars()
        .take(900)
        .collect()
}

impl CockpitStore {
    fn decorate_ask_project(&self, raw_proj: &str) -> (String, String, String) {
        let needle = raw_proj.trim().to_ascii_lowercase();
        if needle == "system" || needle == "sidebar hygiene" {
            return (
                "Sidebar Hygiene".to_string(),
                "🧹".to_string(),
                "#14b8a6".to_string(),
            );
        }
        let overrides = self.load_cockpit_project_overrides().unwrap_or_default();
        for ov in overrides.values() {
            if ov.agy_project_id.eq_ignore_ascii_case(&needle)
                || (!ov.display_name.is_empty()
                    && ov.display_name.to_ascii_lowercase().contains(&needle))
            {
                let label = if ov.display_name.is_empty() {
                    raw_proj.trim().to_string()
                } else {
                    ov.display_name.clone()
                };
                let icon = if ov.color_icon.is_empty() {
                    "▫️".to_string()
                } else {
                    ov.color_icon.clone()
                };
                let hex = if ov.spine_hex.is_empty() {
                    "#38bdf8".to_string()
                } else {
                    ov.spine_hex.clone()
                };
                return (label, icon, hex);
            }
        }
        (
            if raw_proj.trim().is_empty() {
                "General".to_string()
            } else {
                raw_proj.trim().to_string()
            },
            "🔵".to_string(),
            "#38bdf8".to_string(),
        )
    }

    pub fn list_cockpit_asks(
        &self,
        include_resolved: bool,
    ) -> Result<Vec<AskArchitectCard>, String> {
        let conn = self.open_local_read_conn()?;
        let sql = if include_resolved {
            "SELECT ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms
             FROM cockpit_asks ORDER BY created_at_ms DESC LIMIT 30"
        } else {
            "SELECT ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms
             FROM cockpit_asks WHERE status IN ('pending', 'parked') ORDER BY created_at_ms DESC"
        };
        let live_ids: std::collections::HashSet<String> = self
            .cockpit
            .inner
            .lock()
            .map(|g| g.waiters.keys().cloned().collect())
            .unwrap_or_default();

        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, i64>(13)?.max(0) as u64,
                    r.get::<_, i64>(14)?.max(0) as u64,
                ))
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            let (
                ask_id,
                raw_proj,
                conversation_id,
                question,
                option_a,
                option_b,
                recommendation,
                context_line,
                details,
                triage_items_json,
                status,
                choice,
                note,
                created_at_ms,
                resolved_at_ms,
            ) = row.map_err(|e| e.to_string())?;
            let is_hygiene = ask_id == crate::agy_hygiene::SYS_CLOSE_TRIAGE_ASK_ID;
            let (project, proj_icon, spine_hex) = if is_hygiene {
                (
                    "Sidebar Hygiene".to_string(),
                    "🧹".to_string(),
                    "#14b8a6".to_string(),
                )
            } else {
                self.decorate_ask_project(&raw_proj)
            };
            let live_waiting = !is_hygiene && live_ids.contains(&ask_id);
            let card_kind = if is_hygiene {
                "system_hygiene".to_string()
            } else if live_waiting {
                "live_ask".to_string()
            } else {
                "parked_ask".to_string()
            };
            let details = normalize_ask_details(&details);
            let triage_items: Vec<AskTriageItem> =
                serde_json::from_str(&triage_items_json).unwrap_or_default();
            out.push(AskArchitectCard {
                ask_id,
                card_kind,
                project,
                proj_icon,
                spine_hex,
                conversation_id,
                question,
                option_a,
                option_b,
                recommendation,
                context_line,
                details,
                triage_items,
                status,
                choice,
                note,
                live_waiting,
                created_at_ms,
                resolved_at_ms,
            });
        }
        if !include_resolved {
            out.sort_by(|a, b| {
                let rank = |k: &str| match k {
                    "live_ask" => 0,
                    "parked_ask" => 1,
                    "system_hygiene" => 2,
                    _ => 3,
                };
                rank(&a.card_kind)
                    .cmp(&rank(&b.card_kind))
                    .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            });
        }
        Ok(out)
    }

    pub(crate) fn open_ask_architect(
        &self,
        req: &AskArchitectRequest,
    ) -> Result<(AskArchitectCard, oneshot::Receiver<AskResolutionSignal>), String> {
        let q = req.question.trim();
        let a = req.option_a.trim();
        let b = req.option_b.trim();
        if q.is_empty() || a.is_empty() || b.is_empty() {
            return Err("question, option_a, and option_b are all required".to_string());
        }
        let details = normalize_ask_details(&req.details);
        let ts = now_ms();
        let seq = ASK_SEQ.fetch_add(1, Ordering::Relaxed);
        let ask_id = format!("ask-{ts:x}-{seq}");
        let conn = self.open_local_conn()?;
        conn.execute(
            "INSERT INTO cockpit_asks
             (ask_id, project, conversation_id, question, option_a, option_b, recommendation, context_line, details, triage_items_json, status, choice, note, created_at_ms, resolved_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', 'pending', '', '', ?10, 0)",
            params![
                ask_id,
                req.project.trim(),
                req.conversation_id.trim(),
                q,
                a,
                b,
                req.recommendation.trim(),
                req.context_line.trim(),
                details,
                ts as i64
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);

        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.cockpit.inner.lock() {
            guard.waiters.insert(ask_id.clone(), tx);
        }

        let (project, proj_icon, spine_hex) = self.decorate_ask_project(&req.project);
        let card = AskArchitectCard {
            ask_id: ask_id.clone(),
            card_kind: "live_ask".to_string(),
            project,
            proj_icon,
            spine_hex,
            conversation_id: req.conversation_id.trim().to_string(),
            question: q.to_string(),
            option_a: a.to_string(),
            option_b: b.to_string(),
            recommendation: req.recommendation.trim().to_string(),
            context_line: req.context_line.trim().to_string(),
            details,
            triage_items: Vec::new(),
            status: "pending".to_string(),
            choice: String::new(),
            note: String::new(),
            live_waiting: true,
            created_at_ms: ts,
            resolved_at_ms: 0,
        };
        self.emit_with_payload(
            "ask_opened",
            &req.project,
            &ask_id,
            Some(serde_json::to_value(&card).unwrap_or_else(|_| json!({}))),
        );
        Ok((card, rx))
    }

    pub(crate) fn park_ask_on_timeout(
        &self,
        card: &AskArchitectCard,
    ) -> Result<AskArchitectOutcome, String> {
        if let Ok(mut guard) = self.cockpit.inner.lock() {
            guard.waiters.remove(&card.ask_id);
        }
        let conn = self.open_local_conn()?;
        conn.execute(
            "UPDATE cockpit_asks SET status = 'parked' WHERE ask_id = ?1 AND status = 'pending'",
            params![card.ask_id],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.emit("cockpit_updated", &card.project, &card.ask_id);
        Ok(AskArchitectOutcome {
            ask_id: card.ask_id.clone(),
            status: "parked".to_string(),
            choice: String::new(),
            option_chosen: String::new(),
            note: "Architect did not respond within timeout (deep in focus or away); question is parked in Cockpit Radar & Asks.".to_string(),
        })
    }

    /// Resolves a live (`oneshot`) or parked `ask_architect` card from Attention Radar or Desktop HUD.
    pub fn resolve_cockpit_ask(&self, req: AskResolveRequest) -> Result<AskArchitectCard, String> {
        let ask_id = req.ask_id.trim();
        let norm_choice = req.choice.trim().to_ascii_lowercase();
        if ask_id == crate::agy_hygiene::SYS_CLOSE_TRIAGE_ASK_ID {
            let op = if norm_choice == "a" {
                "close_all"
            } else {
                "snooze"
            };
            let _ = self.execute_close_triage(crate::agy_hygiene::CloseTriageActionRequest {
                op: op.to_string(),
                conversation_ids: Vec::new(),
                snooze_hours: Some(4),
            })?;
            return Ok(self
                .list_cockpit_asks(true)?
                .into_iter()
                .find(|c| c.ask_id == ask_id)
                .unwrap_or_else(|| AskArchitectCard {
                    ask_id: ask_id.to_string(),
                    card_kind: "system_hygiene".to_string(),
                    project: "Sidebar Hygiene".to_string(),
                    spine_hex: "#14b8a6".to_string(),
                    status: if norm_choice == "a" {
                        "answered"
                    } else {
                        "dismissed"
                    }
                    .to_string(),
                    choice: norm_choice,
                    ..AskArchitectCard::default()
                }));
        }
        let new_status = match norm_choice.as_str() {
            "a" | "b" => "answered",
            "park" => "parked",
            "dismiss" => "dismissed",
            other => {
                return Err(format!(
                    "Unsupported ask choice '{other}' (expected a|b|park|dismiss)"
                ));
            }
        };
        let ts = now_ms();
        let conn = self.open_local_conn()?;
        let changed = conn
            .execute(
                "UPDATE cockpit_asks
                 SET status = ?2, choice = ?3, note = ?4, resolved_at_ms = ?5
                 WHERE ask_id = ?1",
                params![
                    ask_id,
                    new_status,
                    if matches!(norm_choice.as_str(), "a" | "b") {
                        &norm_choice
                    } else {
                        ""
                    },
                    req.note.trim(),
                    ts as i64
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err(format!("Unknown ask_id '{ask_id}'"));
        }
        drop(conn);

        if let Ok(mut guard) = self.cockpit.inner.lock()
            && let Some(tx) = guard.waiters.remove(ask_id)
        {
            let _ = tx.send(AskResolutionSignal {
                status: new_status.to_string(),
                choice: norm_choice.clone(),
                note: req.note.trim().to_string(),
            });
        }

        let updated = self
            .list_cockpit_asks(true)?
            .into_iter()
            .find(|c| c.ask_id == ask_id)
            .ok_or_else(|| format!("Resolved ask '{ask_id}' missing"))?;

        self.emit_with_payload(
            "ask_resolved",
            &updated.project,
            ask_id,
            Some(serde_json::to_value(&updated).unwrap_or_else(|_| json!({}))),
        );
        Ok(updated)
    }
}

/// Non-blocking async orchestration holding open `ask_architect` on a Tokio `oneshot` channel without occupying `spawn_blocking` threads.
pub async fn ask_architect_async(
    store: CockpitStore,
    req: AskArchitectRequest,
) -> Result<AskArchitectOutcome, String> {
    let timeout_secs = req.timeout_secs.unwrap_or(90).clamp(2, 300);
    let st_open = store.clone();
    let req_clone = req.clone();
    let (card, rx) = tokio::task::spawn_blocking(move || st_open.open_ask_architect(&req_clone))
        .await
        .map_err(|e| format!("ask_architect join error: {e}"))??;

    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(sig)) => {
            let option_chosen = match sig.choice.as_str() {
                "a" => card.option_a.clone(),
                "b" => card.option_b.clone(),
                _ => String::new(),
            };
            Ok(AskArchitectOutcome {
                ask_id: card.ask_id,
                status: sig.status,
                choice: sig.choice,
                option_chosen,
                note: sig.note,
            })
        }
        _ => {
            let st_park = store.clone();
            tokio::task::spawn_blocking(move || st_park.park_ask_on_timeout(&card))
                .await
                .map_err(|e| format!("ask_architect park join error: {e}"))?
        }
    }
}
