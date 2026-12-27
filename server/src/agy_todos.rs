//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/agy_todos.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Machine-local AuDHD `< 20`-cap Todo & Active-Project Sidetrack Markdown parser, Top-3 Focus manager, MCP checklist formatter, and `< 2 ms` atomic file writer.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const TODO_ACTIVE_CAP: usize = 20;
pub const TOP_FOCUS_CAP: usize = 3;
const MAX_RECENT_DONE: usize = 15;

/// Source metadata for an Active project's `<workspace>/SIDETRACKS.md`.
#[derive(Debug, Clone)]
pub struct ActiveSidetrackSource {
    pub project_id: String,
    pub project_name: String,
    pub color_icon: String,
    pub spine_hex: String,
    pub sidetracks_path: PathBuf,
}

/// Single parsed checkbox item from `TODOS.md` or an Active project's `SIDETRACKS.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CockpitTodoItem {
    pub id: String,
    pub text: String,
    pub done: bool,
    pub top_focus: bool,
    /// `"todos"` or `"sidetrack"`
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
    pub sidetracks: Vec<CockpitTodoItem>,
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
    /// Optional Active project ID or project name when routing to `<workspace>/SIDETRACKS.md`.
    #[serde(default)]
    pub target_project_id: String,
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
    active_sources: &[ActiveSidetrackSource],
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
            for src in active_sources {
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

/// Loads `TODOS.md` (if configured) plus unchecked `- [ ]` items from all Active projects' `SIDETRACKS.md`.
pub fn load_todos_snapshot(
    todos_path: Option<&Path>,
    active_sources: &[ActiveSidetrackSource],
    notice: Option<String>,
) -> CockpitTodosSnapshot {
    load_todos_snapshot_with_cap(todos_path, active_sources, notice, TODO_ACTIVE_CAP)
}

pub fn load_todos_snapshot_with_cap(
    todos_path: Option<&Path>,
    active_sources: &[ActiveSidetrackSource],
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
                infer_project_tag_meta(&text, "🎯", "#38bdf8", active_sources);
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
                infer_project_tag_meta(&text, "📋", "#64748b", active_sources);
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
                infer_project_tag_meta(&text, "✓", "#22c55e", active_sources);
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

    for src in active_sources {
        let Ok(raw) = fs::read_to_string(&src.sidetracks_path) else {
            continue;
        };
        for (line_idx, line) in raw.lines().enumerate() {
            if let Some((done, text)) = parse_checkbox_line(line)
                && !done
            {
                snap.sidetracks.push(CockpitTodoItem {
                    id: format!("side::{}::{line_idx}", src.project_id),
                    text,
                    done: false,
                    top_focus: false,
                    source_kind: "sidetrack".to_string(),
                    project_id: src.project_id.clone(),
                    project_name: src.project_name.clone(),
                    project_icon: src.color_icon.clone(),
                    spine_hex: src.spine_hex.clone(),
                    line_index: line_idx,
                });
            }
        }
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
        "# Todo Checklist ({}/{} Active Cap · {} Top Focus · {} Project Sidetracks · {} Recently Done)",
        snap.active_count,
        snap.cap,
        snap.top_focus.len(),
        snap.sidetracks.len(),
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

    if !snap.sidetracks.is_empty() {
        lines.push(String::new());
        lines.push(format!("## 🧭 Active Project Sidetracks ({})", snap.sidetracks.len()));
        for item in &snap.sidetracks {
            lines.push(format!(
                "- [ ] `{}` ({} {}) — {}",
                item.id, item.project_icon, item.project_name, item.text
            ));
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

fn find_sidetrack_source<'a>(
    active_sources: &'a [ActiveSidetrackSource],
    needle: &str,
) -> Option<&'a ActiveSidetrackSource> {
    let n = needle.trim();
    if n.is_empty() {
        return None;
    }
    let low = n.to_ascii_lowercase();
    active_sources.iter().find(|s| {
        s.project_id.eq_ignore_ascii_case(n) || s.project_name.to_ascii_lowercase() == low
    }).or_else(|| {
        active_sources
            .iter()
            .find(|s| s.project_name.to_ascii_lowercase().contains(&low))
    })
}

fn resolve_item_id_by_match_text(
    todos_path: Option<&Path>,
    active_sources: &[ActiveSidetrackSource],
    match_text: &str,
) -> Option<String> {
    let needle = match_text.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let snap = load_todos_snapshot(todos_path, active_sources, None);
    snap.top_focus
        .iter()
        .chain(snap.queue.iter())
        .chain(snap.sidetracks.iter())
        .chain(snap.recent_done.iter())
        .find(|item| item.text.to_ascii_lowercase().contains(&needle))
        .map(|item| item.id.clone())
}

/// Applies an atomic read or mutation (`read`, `add`, `check`, `uncheck`, `toggle_done`, `edit`, `drop`, `promote_top`, `clear_done`).
#[cfg(test)]
pub fn mutate_todos(
    todos_path: Option<&Path>,
    active_sources: &[ActiveSidetrackSource],
    req: &TodosMutateRequest,
) -> Result<CockpitTodosSnapshot, String> {
    mutate_todos_with_cap(todos_path, active_sources, req, TODO_ACTIVE_CAP)
}

pub fn mutate_todos_with_cap(
    todos_path: Option<&Path>,
    active_sources: &[ActiveSidetrackSource],
    req: &TodosMutateRequest,
    todo_cap: usize,
) -> Result<CockpitTodosSnapshot, String> {
    let cap = todo_cap.clamp(5, 200);
    let op = req.op.trim();
    if op.is_empty() || op == "read" || op == "list" {
        return Ok(load_todos_snapshot_with_cap(todos_path, active_sources, None, cap));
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

            if !req.target_project_id.trim().is_empty()
                && let Some(src) = find_sidetrack_source(active_sources, &req.target_project_id)
            {
                for clean in &raw_entries {
                    append_sidetrack_bullet(&src.sidetracks_path, &src.project_name, clean)?;
                }
                return Ok(load_todos_snapshot_with_cap(
                    todos_path,
                    active_sources,
                    Some(format!(
                        "Parked {} spark(s) in {} SIDETRACKS.md",
                        raw_entries.len(),
                        src.project_name
                    )),
                    cap,
                ));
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
            Ok(load_todos_snapshot_with_cap(todos_path, active_sources, Some(note), cap))
        }
        "clear_done" => {
            let tp = todos_path.ok_or_else(|| "TODOS.md path is not configured".to_string())?;
            let mut doc = parse_todos_file(tp);
            let cleared = doc.done_items.len();
            doc.done_items.clear();
            write_atomic(tp, &render_todos_doc(&doc))?;
            Ok(load_todos_snapshot_with_cap(
                todos_path,
                active_sources,
                Some(format!("Cleared {cleared} completed item(s)")),
                cap,
            ))
        }
        "check" | "uncheck" | "toggle_done" | "edit" | "drop" | "promote_top" => {
            let resolved_id = if !req.item_id.trim().is_empty() {
                req.item_id.trim().to_string()
            } else if let Some(found) =
                resolve_item_id_by_match_text(todos_path, active_sources, &req.match_text)
            {
                found
            } else {
                return Err("Provide a valid item_id or match_text matching a current todo item.".to_string());
            };
            let id = resolved_id.as_str();

            if let Some(rest) = id.strip_prefix("side::") {
                let (pid, idx_str) = rest
                    .rsplit_once("::")
                    .ok_or_else(|| format!("Invalid sidetrack item_id '{id}'"))?;
                let line_idx: usize = idx_str
                    .parse()
                    .map_err(|_| format!("Invalid sidetrack line index '{id}'"))?;
                let src = active_sources
                    .iter()
                    .find(|s| s.project_id == pid)
                    .ok_or_else(|| format!("Active project '{pid}' not found"))?;

                if op == "uncheck" {
                    return Ok(load_todos_snapshot(
                        todos_path,
                        active_sources,
                        Some("Sidetrack item is already unchecked".to_string()),
                    ));
                }
                if op == "edit" {
                    let clean = req.text.trim().replace(['\r', '\n'], " ");
                    if clean.is_empty() {
                        return Err("Updated todo text cannot be empty".to_string());
                    }
                    edit_sidetrack_line(&src.sidetracks_path, line_idx, &clean)?;
                    return Ok(load_todos_snapshot(
                        todos_path,
                        active_sources,
                        Some(format!("Updated {} sidetrack", src.project_name)),
                    ));
                }

                let side_op = if op == "check" { "toggle_done" } else { op };
                let extracted = mutate_sidetrack_line(&src.sidetracks_path, line_idx, side_op)?;
                if let Some(extracted_text) = extracted
                    && let Some(tp) = todos_path
                {
                    let tagged = if extracted_text.starts_with('[') || extracted_text.starts_with("**[") {
                        extracted_text
                    } else {
                        format!("[{}] {extracted_text}", src.project_name)
                    };
                    if side_op == "promote_top" {
                        let mut doc = parse_todos_file(tp);
                        if doc.top_items.len() >= TOP_FOCUS_CAP {
                            let demoted = doc.top_items.pop().unwrap_or_default();
                            if !demoted.is_empty() {
                                doc.queue_items.insert(0, demoted);
                            }
                        }
                        doc.top_items.insert(0, tagged);
                        write_atomic(tp, &render_todos_doc(&doc))?;
                    } else if side_op == "toggle_done" {
                        // Reflect checked-off sidetrack in Recently Done so the checkbox state is visible & undoable!
                        let mut doc = parse_todos_file(tp);
                        doc.done_items.insert(0, tagged);
                        doc.done_items.truncate(MAX_RECENT_DONE);
                        write_atomic(tp, &render_todos_doc(&doc))?;
                    }
                }
                let msg = match op {
                    "check" | "toggle_done" => format!("Checked off {} sidetrack", src.project_name),
                    "promote_top" => format!("Promoted {} sidetrack to Top 3 Focus", src.project_name),
                    _ => format!("Dropped {} sidetrack", src.project_name),
                };
                return Ok(load_todos_snapshot(todos_path, active_sources, Some(msg)));
            }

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
                active_sources,
                Some(notice.to_string()),
                cap,
            ))
        }
        other => Err(format!("Unsupported todos op '{other}'")),
    }
}

fn append_sidetrack_bullet(path: &Path, proj_name: &str, text: &str) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_else(|_| {
        format!("# 🧭 {proj_name} — Parked Sidetracks & Sparks\n\n## 💡 Parked Sparks\n")
    });
    let sep = if existing.ends_with('\n') { "" } else { "\n" };
    let next = format!("{existing}{sep}- [ ] {text}\n");
    write_atomic(path, &next)
}

fn edit_sidetrack_line(path: &Path, line_idx: usize, new_text: &str) -> Result<(), String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
    if line_idx >= lines.len() {
        return Err("Sidetrack line index out of range".to_string());
    }
    if parse_checkbox_line(&lines[line_idx]).is_none() {
        return Err("Target sidetrack line is no longer a checkbox".to_string());
    }
    lines[line_idx] = format!("- [ ] {new_text}");
    let mut out = lines.join("\n");
    out.push('\n');
    write_atomic(path, &out)
}

fn mutate_sidetrack_line(path: &Path, line_idx: usize, op: &str) -> Result<Option<String>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
    if line_idx >= lines.len() {
        return Err("Sidetrack line index out of range".to_string());
    }
    let Some((_, item_text)) = parse_checkbox_line(&lines[line_idx]) else {
        return Err("Target sidetrack line is no longer a checkbox".to_string());
    };
    if matches!(op, "drop" | "promote_top" | "toggle_done") {
        lines.remove(line_idx);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    write_atomic(path, &out)?;
    Ok(Some(item_text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_20_item_cap_top_3_focus_batch_check_edit_and_sidetrack_done_reflection() {
        let dir = std::env::temp_dir().join(format!("cb_todos_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let todos_file = dir.join("TODOS.md");
        let side_file = dir.join("SIDETRACKS.md");
        fs::write(&side_file, "# Sparks\n- [ ] Test FPGA LUT6 packing\n").unwrap();
        let sources = vec![ActiveSidetrackSource {
            project_id: "proj-1".into(),
            project_name: "VectorCore".into(),
            color_icon: "🟠".into(),
            spine_hex: "#f97316".into(),
            sidetracks_path: side_file,
        }];
        for i in 0..20 {
            let req = TodosMutateRequest { op: "add".into(), text: format!("Task #{i}"), top_focus: i < 2, ..Default::default() };
            mutate_todos(Some(&todos_file), &sources, &req).expect("add under 20 cap");
        }
        let over = TodosMutateRequest { op: "add".into(), text: "Overflow #21".into(), ..Default::default() };
        assert!(mutate_todos(Some(&todos_file), &sources, &over).is_err());

        let chk = TodosMutateRequest { op: "check".into(), match_text: "Task #0".into(), ..Default::default() };
        let after_chk = mutate_todos(Some(&todos_file), &sources, &chk).unwrap();
        assert_eq!((after_chk.active_count, after_chk.recent_done.len()), (19, 1));

        let edt = TodosMutateRequest { op: "edit".into(), item_id: "todos::top::0".into(), text: "[SpecGraph] Refined Top Task #1".into(), ..Default::default() };
        let after_edit = mutate_todos(Some(&todos_file), &sources, &edt).unwrap();
        assert_ne!(after_edit.top_focus[0].project_icon, "");

        let side_chk = TodosMutateRequest { op: "check".into(), item_id: after_edit.sidetracks[0].id.clone(), ..Default::default() };
        let after_side = mutate_todos(Some(&todos_file), &sources, &side_chk).unwrap();
        assert!(after_side.sidetracks.is_empty() && after_side.recent_done[0].text.contains("VectorCore"));
        assert!(format_todos_markdown(&after_side).contains("- [x]"));
        let _ = fs::remove_dir_all(&dir);
    }
}
