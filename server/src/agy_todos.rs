//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_todos.rs
//!
//! 1. RESPONSIBILITY:
//!    - Machine-local AuDHD `< 20`-cap `TODOS.md` Markdown parser, Top-3 Focus queue manager, `[Project]` color-spine tag resolver, MCP checklist formatter, and `< 2 ms` atomic file writer.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `ProjectSpineMeta`, `CockpitTodoItem`, `CockpitTodosSnapshot`, `TodosMutateRequest`, `ensure_starter_todos_file`, `load_todos_snapshot_with_cap`, `format_todos_markdown`, and `mutate_todos_with_cap`.
//!    - Excludes: SSE broadcast and `CockpitStore` snapshot wrapping (`agy_hygiene.rs`, `agy_catalog.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Enforce configurable active queue cap (default `20`, clamped `5..=200`), `TOP_FOCUS_CAP = 3`, and `MAX_RECENT_DONE = 15`.
//!    - Write `TODOS.md` atomically via PID-suffixed temp file + rename so concurrent readers/watchers never observe partial Markdown.
//! 4. DATA & MUTABILITY:
//!    - Stateless parser/formatter operating atomically on the configured local `TODOS.md` file.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `enforces_20_item_cap_top_3_focus_tag_colors_check_uncheck_and_edit` unit tests.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const TODO_ACTIVE_CAP: usize = 20;
pub const TOP_FOCUS_CAP: usize = 3;
const MAX_RECENT_DONE: usize = 15;

/// Lightweight project metadata used only to color-code `[Project]` tags inside `TODOS.md`.
#[derive(Debug, Clone)]
pub struct ProjectSpineMeta {
    pub project_id: String,
    pub project_name: String,
    pub color_icon: String,
    pub spine_hex: String,
}

/// Single parsed checkbox item from `TODOS.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitTodoItem {
    pub id: String,
    pub text: String,
    pub done: bool,
    pub top_focus: bool,
    /// `"todos"`
    pub source_kind: String,
    pub project_id: String,
    pub project_name: String,
    pub project_icon: String,
    pub spine_hex: String,
    pub line_index: usize,
}

/// Complete Todos checklist payload enforcing the `< 20` zero-guilt active cap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitTodosSnapshot {
    pub configured: bool,
    pub todos_path: String,
    pub active_count: usize,
    pub cap: usize,
    pub top_cap: usize,
    pub top_focus: Vec<CockpitTodoItem>,
    pub queue: Vec<CockpitTodoItem>,
    pub recent_done: Vec<CockpitTodoItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Read / Mutation request for MCP `manage_todos`, `Todos` App UI, and Monitor-2 HUD Todo Drawer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TodosMutateRequest {
    /// `"read" | "add" | "check" | "uncheck" | "toggle_done" | "edit" | "drop" | "promote_top" | "clear_done"`
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub text: String,
    /// Optional batch of items for `"add"` so AI chats can seed multi-step checklists in 1 call.
    #[serde(default)]
    pub items: Vec<String>,
    #[serde(default)]
    pub item_id: String,
    /// Optional case-insensitive substring fallback when an AI chat references a todo by text instead of `item_id`.
    #[serde(default)]
    pub match_text: String,
    #[serde(default)]
    pub top_focus: bool,
    /// Optional project tag (e.g. `"Frontend"`, `"VectorCore"`) to decorate a `TODOS.md` item with `[Project]` color spine.
    #[serde(default)]
    pub project: String,
}

#[derive(Debug, Default)]
struct ParsedTodosDoc {
    top_items: Vec<String>,
    queue_items: Vec<String>,
    done_items: Vec<String>,
}

fn parse_checkbox_line(raw: &str) -> Option<(bool, String)> {
    let trimmed = raw.trim_start();
    let rest = trimmed
        .strip_prefix("- [")
        .or_else(|| trimmed.strip_prefix("* ["))?;
    let mut chars = rest.chars();
    let mark = chars.next()?;
    let close = chars.next()?;
    if close != ']' {
        return None;
    }
    let done = matches!(mark, 'x' | 'X');
    if !done && mark != ' ' && mark != '~' {
        return None;
    }
    let body = chars.as_str().trim();
    if body.is_empty() {
        return None;
    }
    Some((done, body.to_string()))
}

fn parse_todos_file(path: &Path) -> ParsedTodosDoc {
    let Ok(raw) = fs::read_to_string(path) else {
        return ParsedTodosDoc::default();
    };
    let mut doc = ParsedTodosDoc::default();
    let mut in_top_section = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            let lower = t.to_ascii_lowercase();
            in_top_section = lower.contains("top 3") || lower.contains("top focus");
            continue;
        }
        if let Some((done, mut text)) = parse_checkbox_line(t) {
            if done {
                doc.done_items.push(text);
            } else {
                let explicit_top = text.starts_with("[TOP]") || text.starts_with("🔥");
                if explicit_top {
                    text = text
                        .trim_start_matches("[TOP]")
                        .trim_start_matches('🔥')
                        .trim()
                        .to_string();
                }
                if (in_top_section || explicit_top) && doc.top_items.len() < TOP_FOCUS_CAP {
                    doc.top_items.push(text);
                } else {
                    doc.queue_items.push(text);
                }
            }
        }
    }
    if doc.done_items.len() > MAX_RECENT_DONE {
        doc.done_items.truncate(MAX_RECENT_DONE);
    }
    doc
}

fn render_todos_doc(doc: &ParsedTodosDoc) -> String {
    let mut out = Vec::new();
    out.push("# 🎯 Focus Queue".to_string());
    out.push(String::new());
    out.push("## 🔥 Top 3 Focus".to_string());
    for item in &doc.top_items {
        out.push(format!("- [ ] {item}"));
    }
    out.push(String::new());
    out.push("## 📋 Active Queue".to_string());
    for item in &doc.queue_items {
        out.push(format!("- [ ] {item}"));
    }
    if !doc.done_items.is_empty() {
        out.push(String::new());
        out.push("## ✓ Recently Done".to_string());
        for item in doc.done_items.iter().take(MAX_RECENT_DONE) {
            out.push(format!("- [x] {item}"));
        }
    }
    out.push(String::new());
    out.join("\n")
}

pub fn ensure_starter_todos_file(path: &Path) {
    if path.exists() {
        return;
    }
    let starter = render_todos_doc(&ParsedTodosDoc::default());
    let _ = write_atomic(path, &starter);
}

fn write_atomic(dest: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, content.as_bytes())
        .map_err(|e| format!("Failed writing temp file {}: {e}", tmp.display()))?;
    if fs::rename(&tmp, dest).is_err() {
        fs::write(dest, content.as_bytes())
            .map_err(|e| format!("Failed writing {}: {e}", dest.display()))?;
        let _ = fs::remove_file(&tmp);
    }
    Ok(())
}

fn infer_project_tag_meta(
    text: &str,
    default_icon: &str,
    default_hex: &str,
    project_metas: &[ProjectSpineMeta],
) -> (String, String, String, String) {
    let trimmed = text.trim_start();
    let tag_candidate = if let Some(rest) = trimmed.strip_prefix("**[") {
        rest.split(']').next()
    } else if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next()
    } else {
        None
    };

    if let Some(raw_tag) = tag_candidate {
        let tag_clean = raw_tag.trim();
        let low = tag_clean.to_ascii_lowercase();
        if !low.is_empty() {
            for src in project_metas {
                let s_low = src.project_name.to_ascii_lowercase();
                if low == s_low || low.starts_with(&s_low) || s_low.contains(&low) {
                    return (
                        src.project_id.clone(),
                        src.project_name.clone(),
                        src.color_icon.clone(),
                        src.spine_hex.clone(),
                    );
                }
            }
            let (_, icon, hex) = crate::antigravity_bridge::resolve_default_project_spine(&low);
            return (
                String::new(),
                tag_clean.to_string(),
                icon.to_string(),
                hex.to_string(),
            );
        }
    }
    (
        String::new(),
        "Personal Queue".to_string(),
        default_icon.to_string(),
        default_hex.to_string(),
    )
}

/// Loads the single local `TODOS.md` (if configured).
#[cfg(test)]
#[allow(dead_code)]
pub fn load_todos_snapshot(
    todos_path: Option<&Path>,
    project_metas: &[ProjectSpineMeta],
    notice: Option<String>,
) -> CockpitTodosSnapshot {
    load_todos_snapshot_with_cap(todos_path, project_metas, notice, TODO_ACTIVE_CAP)
}

pub fn load_todos_snapshot_with_cap(
    todos_path: Option<&Path>,
    project_metas: &[ProjectSpineMeta],
    notice: Option<String>,
    todo_cap: usize,
) -> CockpitTodosSnapshot {
    let cap = todo_cap.clamp(5, 200);
    let mut snap = CockpitTodosSnapshot {
        configured: todos_path.is_some(),
        todos_path: todos_path
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cap,
        top_cap: TOP_FOCUS_CAP,
        notice,
        ..CockpitTodosSnapshot::default()
    };

    if let Some(tp) = todos_path {
        let doc = parse_todos_file(tp);
        for (idx, text) in doc.top_items.into_iter().enumerate() {
            let (pid, pname, picon, phex) =
                infer_project_tag_meta(&text, "🎯", "#38bdf8", project_metas);
            snap.top_focus.push(CockpitTodoItem {
                id: format!("todos::top::{idx}"),
                text,
                done: false,
                top_focus: true,
                source_kind: "todos".to_string(),
                project_id: pid,
                project_name: pname,
                project_icon: picon,
                spine_hex: phex,
                line_index: idx,
            });
        }
        for (idx, text) in doc.queue_items.into_iter().enumerate() {
            let (pid, pname, picon, phex) =
                infer_project_tag_meta(&text, "📋", "#64748b", project_metas);
            snap.queue.push(CockpitTodoItem {
                id: format!("todos::queue::{idx}"),
                text,
                done: false,
                top_focus: false,
                source_kind: "todos".to_string(),
                project_id: pid,
                project_name: pname,
                project_icon: picon,
                spine_hex: phex,
                line_index: idx,
            });
        }
        for (idx, text) in doc.done_items.into_iter().enumerate() {
            let (pid, pname, picon, phex) =
                infer_project_tag_meta(&text, "✓", "#22c55e", project_metas);
            snap.recent_done.push(CockpitTodoItem {
                id: format!("todos::done::{idx}"),
                text,
                done: true,
                top_focus: false,
                source_kind: "todos".to_string(),
                project_id: pid,
                project_name: pname,
                project_icon: picon,
                spine_hex: phex,
                line_index: idx,
            });
        }
        snap.active_count = snap.top_focus.len() + snap.queue.len();
    }

    snap
}

/// Formats `CockpitTodosSnapshot` as a crisp Markdown checklist with `item_id`s so AI chats can read & check boxes accurately.
pub fn format_todos_markdown(snap: &CockpitTodosSnapshot) -> String {
    let mut lines = Vec::new();
    if let Some(note) = &snap.notice {
        lines.push(format!("> {note}"));
        lines.push(String::new());
    }
    lines.push(format!(
        "# Todo Checklist ({}/{} Active Cap · {} Top Focus · {} Recently Done)",
        snap.active_count,
        snap.cap,
        snap.top_focus.len(),
        snap.recent_done.len()
    ));

    lines.push(String::new());
    lines.push(format!("## 🔥 Top 3 Focus ({}/{})", snap.top_focus.len(), snap.top_cap));
    if snap.top_focus.is_empty() {
        lines.push("_(none)_".to_string());
    } else {
        for item in &snap.top_focus {
            lines.push(format!("- [ ] `{}` — {}", item.id, item.text));
        }
    }

    lines.push(String::new());
    lines.push(format!("## 📋 Active Queue ({})", snap.queue.len()));
    if snap.queue.is_empty() {
        lines.push("_(empty)_".to_string());
    } else {
        for item in &snap.queue {
            lines.push(format!("- [ ] `{}` — {}", item.id, item.text));
        }
    }

    if !snap.recent_done.is_empty() {
        lines.push(String::new());
        lines.push(format!("## ✓ Recently Done ({})", snap.recent_done.len()));
        for item in &snap.recent_done {
            lines.push(format!("- [x] `{}` — {}", item.id, item.text));
        }
    }

    lines.join("\n")
}

fn resolve_item_id_by_match_text(
    todos_path: Option<&Path>,
    project_metas: &[ProjectSpineMeta],
    match_text: &str,
) -> Option<String> {
    let needle = match_text.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let snap = load_todos_snapshot_with_cap(todos_path, project_metas, None, TODO_ACTIVE_CAP);
    snap.top_focus
        .iter()
        .chain(snap.queue.iter())
        .chain(snap.recent_done.iter())
        .find(|item| item.text.to_ascii_lowercase().contains(&needle))
        .map(|item| item.id.clone())
}

/// Applies an atomic read or mutation (`read`, `add`, `check`, `uncheck`, `toggle_done`, `edit`, `drop`, `promote_top`, `clear_done`).
#[cfg(test)]
pub fn mutate_todos(
    todos_path: Option<&Path>,
    project_metas: &[ProjectSpineMeta],
    req: &TodosMutateRequest,
) -> Result<CockpitTodosSnapshot, String> {
    mutate_todos_with_cap(todos_path, project_metas, req, TODO_ACTIVE_CAP)
}

pub fn mutate_todos_with_cap(
    todos_path: Option<&Path>,
    project_metas: &[ProjectSpineMeta],
    req: &TodosMutateRequest,
    todo_cap: usize,
) -> Result<CockpitTodosSnapshot, String> {
    let cap = todo_cap.clamp(5, 200);
    let op = req.op.trim();
    if op.is_empty() || op == "read" || op == "list" {
        return Ok(load_todos_snapshot_with_cap(todos_path, project_metas, None, cap));
    }

    match op {
        "add" => {
            let mut raw_entries: Vec<String> = Vec::new();
            if !req.text.trim().is_empty() {
                raw_entries.push(req.text.trim().replace(['\r', '\n'], " "));
            }
            for extra in &req.items {
                let c = extra.trim().replace(['\r', '\n'], " ");
                if !c.is_empty() {
                    raw_entries.push(c);
                }
            }
            if raw_entries.is_empty() {
                return Err("Todo text (or items array) cannot be empty".to_string());
            }

            let proj_tag = req.project.trim();
            if !proj_tag.is_empty() {
                let prefix = format!("[{proj_tag}]");
                for entry in &mut raw_entries {
                    if !entry.starts_with('[') && !entry.starts_with("**[") {
                        *entry = format!("{prefix} {entry}");
                    }
                }
            }

            let tp = todos_path.ok_or_else(|| {
                "TODOS.md path is not configured yet.".to_string()
            })?;
            let mut doc = parse_todos_file(tp);
            let total = doc.top_items.len() + doc.queue_items.len();
            if total + raw_entries.len() > cap {
                return Err(format!(
                    "Focus queue cap reached ({total}/{cap}, adding {}). Check off, drop items, or raise todo_cap in Settings.",
                    raw_entries.len()
                ));
            }
            let added_count = raw_entries.len();
            let mut top_added = 0usize;
            for clean in raw_entries {
                if req.top_focus && doc.top_items.len() < TOP_FOCUS_CAP {
                    doc.top_items.push(clean);
                    top_added += 1;
                } else {
                    doc.queue_items.push(clean);
                }
            }
            let note = if added_count == 1 {
                if top_added == 1 {
                    "Added to Top 3 Focus".to_string()
                } else {
                    "Added to Focus Queue".to_string()
                }
            } else {
                format!("Added {added_count} items to Todo Checklist")
            };
            write_atomic(tp, &render_todos_doc(&doc))?;
            Ok(load_todos_snapshot_with_cap(todos_path, project_metas, Some(note), cap))
        }
        "clear_done" => {
            let tp = todos_path.ok_or_else(|| "TODOS.md path is not configured".to_string())?;
            let mut doc = parse_todos_file(tp);
            let cleared = doc.done_items.len();
            doc.done_items.clear();
            write_atomic(tp, &render_todos_doc(&doc))?;
            Ok(load_todos_snapshot_with_cap(
                todos_path,
                project_metas,
                Some(format!("Cleared {cleared} completed item(s)")),
                cap,
            ))
        }
        "check" | "uncheck" | "toggle_done" | "edit" | "drop" | "promote_top" => {
            let resolved_id = if !req.item_id.trim().is_empty() {
                req.item_id.trim().to_string()
            } else if let Some(found) =
                resolve_item_id_by_match_text(todos_path, project_metas, &req.match_text)
            {
                found
            } else {
                return Err("Provide a valid item_id or match_text matching a current todo item.".to_string());
            };
            let id = resolved_id.as_str();

            let tp = todos_path.ok_or_else(|| "TODOS.md path is not configured".to_string())?;
            let mut doc = parse_todos_file(tp);
            let parts: Vec<&str> = id.split("::").collect();
            if parts.len() != 3 || parts[0] != "todos" {
                return Err(format!("Invalid todo item_id '{id}'"));
            }
            let bucket = parts[1];
            let idx: usize = parts[2]
                .parse()
                .map_err(|_| format!("Invalid todo index in '{id}'"))?;

            let notice = match (op, bucket) {
                ("edit", "top") if idx < doc.top_items.len() => {
                    let clean = req.text.trim().replace(['\r', '\n'], " ");
                    if clean.is_empty() {
                        return Err("Updated todo text cannot be empty".to_string());
                    }
                    doc.top_items[idx] = clean;
                    "Updated Top Focus item"
                }
                ("edit", "queue") if idx < doc.queue_items.len() => {
                    let clean = req.text.trim().replace(['\r', '\n'], " ");
                    if clean.is_empty() {
                        return Err("Updated todo text cannot be empty".to_string());
                    }
                    doc.queue_items[idx] = clean;
                    "Updated Todo item"
                }
                ("edit", "done") if idx < doc.done_items.len() => {
                    let clean = req.text.trim().replace(['\r', '\n'], " ");
                    if clean.is_empty() {
                        return Err("Updated todo text cannot be empty".to_string());
                    }
                    doc.done_items[idx] = clean;
                    "Updated Done item"
                }
                ("drop", "top") if idx < doc.top_items.len() => {
                    doc.top_items.remove(idx);
                    "Dropped item (zero guilt)"
                }
                ("drop", "queue") if idx < doc.queue_items.len() => {
                    doc.queue_items.remove(idx);
                    "Dropped item (zero guilt)"
                }
                ("drop", "done") if idx < doc.done_items.len() => {
                    doc.done_items.remove(idx);
                    "Cleared done item"
                }
                ("check" | "toggle_done", "top") if idx < doc.top_items.len() => {
                    let item = doc.top_items.remove(idx);
                    doc.done_items.insert(0, item);
                    doc.done_items.truncate(MAX_RECENT_DONE);
                    "Checked off Top Focus item"
                }
                ("check" | "toggle_done", "queue") if idx < doc.queue_items.len() => {
                    let item = doc.queue_items.remove(idx);
                    doc.done_items.insert(0, item);
                    doc.done_items.truncate(MAX_RECENT_DONE);
                    "Checked off item"
                }
                ("check", "done") if idx < doc.done_items.len() => {
                    "Item already checked off"
                }
                ("uncheck", "top" | "queue")
                    if (bucket == "top" && idx < doc.top_items.len())
                        || (bucket == "queue" && idx < doc.queue_items.len()) =>
                {
                    "Item already unchecked"
                }
                ("uncheck" | "toggle_done", "done") if idx < doc.done_items.len() => {
                    if doc.top_items.len() + doc.queue_items.len() >= cap {
                        return Err(format!(
                            "Active queue already at {cap}/{cap} cap."
                        ));
                    }
                    let item = doc.done_items.remove(idx);
                    doc.queue_items.insert(0, item);
                    "Unchecked & reopened item"
                }
                ("promote_top", "queue") if idx < doc.queue_items.len() => {
                    let item = doc.queue_items.remove(idx);
                    if doc.top_items.len() >= TOP_FOCUS_CAP {
                        let demoted = doc.top_items.pop().unwrap_or_default();
                        if !demoted.is_empty() {
                            doc.queue_items.insert(0, demoted);
                        }
                    }
                    doc.top_items.insert(0, item);
                    "Promoted to Top 3 Focus"
                }
                ("promote_top", "top") if idx < doc.top_items.len() => {
                    let item = doc.top_items.remove(idx);
                    doc.queue_items.insert(0, item);
                    "Moved back to Active Queue"
                }
                _ => return Err(format!("Todo item '{id}' no longer matches current list; refresh and retry.")),
            };

            write_atomic(tp, &render_todos_doc(&doc))?;
            Ok(load_todos_snapshot_with_cap(
                todos_path,
                project_metas,
                Some(notice.to_string()),
                cap,
            ))
        }
        other => Err(format!("Unsupported todos op '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_20_item_cap_top_3_focus_tag_colors_check_uncheck_and_edit() {
        let dir = std::env::temp_dir().join(format!("cb_todos_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let todos_file = dir.join("TODOS.md");
        let metas = vec![ProjectSpineMeta {
            project_id: "proj-1".into(),
            project_name: "VectorCore".into(),
            color_icon: "🟠".into(),
            spine_hex: "#f97316".into(),
        }];
        for i in 0..20 {
            let req = TodosMutateRequest {
                op: "add".into(),
                text: format!("Task #{i}"),
                top_focus: i < 2,
                ..Default::default()
            };
            mutate_todos(Some(&todos_file), &metas, &req).expect("add under 20 cap");
        }
        let over = TodosMutateRequest { op: "add".into(), text: "Overflow #21".into(), ..Default::default() };
        assert!(mutate_todos(Some(&todos_file), &metas, &over).is_err());

        let chk = TodosMutateRequest { op: "check".into(), match_text: "Task #0".into(), ..Default::default() };
        let after_chk = mutate_todos(Some(&todos_file), &metas, &chk).unwrap();
        assert_eq!((after_chk.active_count, after_chk.recent_done.len()), (19, 1));

        let edt = TodosMutateRequest {
            op: "edit".into(),
            item_id: "todos::top::0".into(),
            text: "[VectorCore] Refined Top Task #1".into(),
            ..Default::default()
        };
        let after_edit = mutate_todos(Some(&todos_file), &metas, &edt).unwrap();
        assert_eq!(after_edit.top_focus[0].project_name, "VectorCore");
        assert_eq!(after_edit.top_focus[0].spine_hex, "#f97316");

        let unchk = TodosMutateRequest { op: "uncheck".into(), item_id: "todos::done::0".into(), ..Default::default() };
        let after_unchk = mutate_todos(Some(&todos_file), &metas, &unchk).unwrap();
        assert_eq!((after_unchk.active_count, after_unchk.recent_done.len()), (20, 0));
        let md = format_todos_markdown(&after_edit);
        assert!(md.contains("- [x]"));
        assert!(!md.contains("Project Sidetracks"));
        let _ = fs::remove_dir_all(&dir);
    }
}
