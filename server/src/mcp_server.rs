//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/mcp_server.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   SEP-1865 Tri-View MCP App server (`radar.html` `aux_pane`, `projects.html` `global`, `todos.html` `global` + `aux_pane`) and model-controllable `manage_todos` / `ask_architect` MCP tools.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

use crate::agy_catalog::CockpitFullSnapshot;
use crate::agy_cockpit::{
    AskArchitectOutcome, AskArchitectRequest, AskResolveRequest, CockpitFocusOpRequest,
    ask_architect_async,
};
use crate::agy_hygiene::{CloseTriageActionRequest, ProjectLifecycleRequest, ThreadMutationRequest};
use crate::agy_todos::{TodosMutateRequest, format_todos_markdown};
use crate::agy_token_burn::format_window_preset_short;
use crate::antigravity_rpc::decode_http_body;
use crate::store::CockpitStore;

pub const RADAR_APP_URI: &str = "ui://agy-cockpit/radar.html";
pub const PROJECTS_APP_URI: &str = "ui://agy-cockpit/projects.html";
pub const TODOS_APP_URI: &str = "ui://agy-cockpit/todos.html";

const BUNDLED_COCKPIT_HTML: &str = include_str!("../assets/cockpit.html");

fn load_cockpit_template() -> String {
    if let Ok(override_path) = env::var("AGY_COCKPIT_HTML")
        && !override_path.trim().is_empty()
        && let Ok(html) = fs::read_to_string(override_path.trim())
        && !html.is_empty()
    {
        return html;
    }
    BUNDLED_COCKPIT_HTML.to_string()
}

fn render_view_html(mode: &str, title: &str, port: u16, auth_token: &str) -> String {
    load_cockpit_template()
        .replace("{{AGY_VIEW_MODE}}", mode)
        .replace("{{AGY_VIEW_TITLE}}", title)
        .replace("{{AGY_SERVER_PORT}}", &port.to_string())
        .replace("{{AGY_AUTH_TOKEN}}", auth_token)
}

pub fn render_standalone_view_html(mode: &str, title: &str, port: u16) -> String {
    render_view_html(mode, title, port, "")
}

fn ui_resource_meta(port: u16) -> Value {
    json!({
        "ui": {
            "prefersBorder": false,
            "csp": {
                "connectDomains": [
                    format!("http://127.0.0.1:{port}"),
                    format!("http://localhost:{port}")
                ]
            }
        }
    })
}

pub fn list_mcp_resources(port: u16) -> Value {
    let meta = ui_resource_meta(port);
    json!({
        "resources": [
            {
                "uri": RADAR_APP_URI,
                "name": "Attention Radar",
                "description": "Zone 3 Top-Right Side Pane (aux_pane): live cross-project ask_architect Option A/B cards, conversations waiting on human reply, North-Star Focus Anchor, Desktop HUD toggle, and focus todos.",
                "mimeType": "text/html;profile=mcp-app",
                "_meta": meta
            },
            {
                "uri": PROJECTS_APP_URI,
                "name": "Projects Switchboard",
                "description": "Zone 1 Full-Page Global View (global): multi-column switchboard for all Active, Parked, and Unused projects plus <15ms FTS5 search across all indexed conversations.",
                "mimeType": "text/html;profile=mcp-app",
                "_meta": meta
            },
            {
                "uri": TODOS_APP_URI,
                "name": "Todos Checklist",
                "description": "Dedicated interactive Todo Checklist App (Left Sidebar global + Side Pane aux_pane + inline chat): Top 3 Focus, Active Queue, Project Sidetracks, and Recently Done synced <2ms with MCP chats and Desktop HUD.",
                "mimeType": "text/html;profile=mcp-app",
                "_meta": meta
            }
        ]
    })
}

pub fn read_mcp_resource(uri: &str, port: u16, auth_token: &str) -> Result<Value, String> {
    let trimmed = uri.trim();
    let (canonical_uri, html) = match trimmed {
        RADAR_APP_URI => (trimmed, render_view_html("radar", "Attention Radar", port, auth_token)),
        PROJECTS_APP_URI => (trimmed, render_view_html("projects", "Projects Switchboard", port, auth_token)),
        TODOS_APP_URI => (trimmed, render_view_html("todos", "Todo Checklist", port, auth_token)),
        _ => return Err(format!("Unknown MCP resource URI '{uri}'")),
    };
    Ok(json!({
        "contents": [
            {
                "uri": canonical_uri,
                "mimeType": "text/html;profile=mcp-app",
                "text": html,
                "_meta": ui_resource_meta(port)
            }
        ]
    }))
}

fn app_only_meta() -> Value {
    json!({ "ui": { "visibility": ["app"] } })
}

pub fn build_cockpit_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "open_cockpit",
            "title": "Attention Radar",
            "description": "Open the Zone 3 Top-Right Side Pane Attention Radar (live cross-project ask_architect Option A/B cards, chats waiting on human reply, North-Star Focus Anchor, Monitor-2 HUD toggle, and <20-cap Focus Todos).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": {
                        "type": "string",
                        "enum": ["radar", "todos"],
                        "description": "Optional initial pane section ('radar' or 'todos')."
                    }
                }
            },
            "_meta": {
                "ui": {
                    "resourceUri": RADAR_APP_URI,
                    "visibility": ["model", "app"]
                }
            }
        }),
        json!({
            "name": "open_projects",
            "title": "Projects",
            "description": "Open the Zone 1 Full-Page Projects Switchboard (multi-column directory of all Active, Parked, and Unused projects, Left-Sidebar visibility toggles, and <15ms FTS5 search across all indexed conversations).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": {
                        "type": "string",
                        "enum": ["active", "parked", "unused", "all"],
                        "description": "Optional initial project lifecycle filter."
                    },
                    "search_query": {
                        "type": "string",
                        "description": "Optional initial FTS5 search query across projects and conversations."
                    }
                }
            },
            "_meta": {
                "ui": {
                    "resourceUri": PROJECTS_APP_URI,
                    "visibility": ["model", "app"]
                }
            }
        }),
        json!({
            "name": "open_todos",
            "title": "Todos",
            "description": "Open the interactive Todo Checklist App (same as Projects: accessible full-page in the Left Sidebar, in the Side Pane, or driven from chat) and read the current <20-cap Top 3 Focus, Active Queue, Project Sidetracks, and Recently Done checklist.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": {
                        "type": "string",
                        "enum": ["all", "top", "queue", "sidetracks", "done"],
                        "description": "Optional initial checklist filter bucket."
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional project name filter (e.g. 'VectorCore', 'SpecGraph', 'Frontend')."
                    }
                }
            },
            "_meta": {
                "ui": {
                    "resourceUri": TODOS_APP_URI,
                    "visibility": ["model", "app"]
                }
            }
        }),
        json!({
            "name": "manage_todos",
            "title": "Read & Control Todo Checklist",
            "description": "Read and control the live Todo Checklist from any Antigravity chat (<2ms atomic sync across TODOS.md, Active SIDETRACKS.md, the Todos MCP App, and the Monitor-2 HUD Todo Drawer). Use op='read' to inspect items & IDs, op='add' (text or items=[...]) to add tasks, op='check' / 'uncheck' / 'toggle_done' (by item_id or match_text) to tick checkboxes, op='edit' to update wording, op='promote_top' for Top 3 Focus, or op='drop' / 'clear_done'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["read", "add", "check", "uncheck", "toggle_done", "edit", "promote_top", "drop", "clear_done"],
                        "description": "Checklist operation (defaults to 'read' when omitted)."
                    },
                    "text": {
                        "type": "string",
                        "description": "Todo text for 'add' or updated text for 'edit'."
                    },
                    "items": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional batch of todo strings for 'add' so multiple steps can be added in one call."
                    },
                    "item_id": {
                        "type": "string",
                        "description": "Exact item ID from read output (e.g. 'todos::top::0', 'todos::queue::1', 'todos::done::0', or 'side::<proj>::<line>')."
                    },
                    "match_text": {
                        "type": "string",
                        "description": "Case-insensitive substring match fallback for 'check', 'uncheck', 'toggle_done', 'edit', 'promote_top', or 'drop' when item_id is omitted."
                    },
                    "top_focus": {
                        "type": "boolean",
                        "description": "For 'add': insert directly into 🔥 Top 3 Focus when capacity permits."
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional project tag for 'add' in TODOS.md (e.g. 'VectorCore', 'SpecGraph', 'Frontend') to attach project color spine."
                    },
                    "target_project_id": {
                        "type": "string",
                        "description": "Optional Active project ID or name to park 'add' items into that project's <workspace>/SIDETRACKS.md instead of TODOS.md."
                    }
                }
            },
            "_meta": {
                "ui": { "visibility": ["model", "app"] }
            }
        }),
        json!({
            "name": "ask_architect",
            "title": "Ask Architect (Live Monitor-2 HUD & Cockpit A/B Choice)",
            "description": "Present a crisp Option A vs. Option B architectural or implementation choice directly on the architect's Desktop Zero-Focus-Steal HUD and Cockpit Radar. Holds open up to timeout_secs (default 90s) for a 1-click same-turn answer; if the architect is deep in focus or away, parks cleanly into Radar & Asks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project name or ANTIGRAVITY_PROJECT_ID." },
                    "question": { "type": "string", "description": "1-sentence high-signal A-vs-B fork question (<= 140 chars so both sides of the fork read cleanly at a glance)." },
                    "option_a": { "type": "string", "description": "Crisp Option A headline + key tradeoff (<= 115 chars; move itemized file/metric lists into 'details')." },
                    "option_b": { "type": "string", "description": "Crisp Option B headline + key tradeoff (<= 115 chars; move itemized file/metric lists into 'details')." },
                    "recommendation": { "type": "string", "description": "Optional 'Option A — <1-clause why>' or 'Option B — <1-clause why>' (<= 120 chars)." },
                    "context_line": { "type": "string", "description": "Optional 1-line file/module hotspot path (<= 95 chars)." },
                    "details": { "type": "string", "description": "Optional multi-line bulleted tradeoffs, specs, or risks (<= 6 short lines separated by real newline \\n) revealed when expanding Details on the HUD card." },
                    "conversation_id": { "type": "string", "description": "Optional ANTIGRAVITY_CONVERSATION_ID so the HUD displays the exact asking chat topic." },
                    "timeout_secs": { "type": "integer", "description": "Seconds to wait for instant 1-click HUD answer before parking (default 90)." }
                },
                "required": ["project", "question", "option_a", "option_b"]
            },
            "_meta": {
                "ui": { "visibility": ["model"] }
            }
        }),
        json!({
            "name": "set_main_project",
            "title": "Set or Clear Main Priority Project",
            "description": "Set, read, or clear the architect's Main Priority Project in AgyCockpit (:4320). Updates the Monitor-2 HUD Active Chats drawer (<2ms SSE) so off-priority project chats display a SIDE badge while Main Project chats stay highlighted. Omit both 'project' and 'clear' to read the current Main Project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Project display name (e.g. 'VectorCore', 'SpecGraph', 'AgyCockpit') or ANTIGRAVITY_PROJECT_ID."
                    },
                    "clear": {
                        "type": "boolean",
                        "description": "Set true to clear the current Main Priority Project."
                    }
                }
            },
            "_meta": {
                "ui": { "visibility": ["model", "app"] }
            }
        }),
        json!({
            "name": "set_chat_status",
            "title": "Set Chat Color Spine & Lifecycle Status",
            "description": "Update an Antigravity conversation's deterministic project color circle, lifecycle badge (WORK/PLAN/CHAT/TODO/HOLD/INFO/DONE/CLOSED), frozen short topic (<=28 chars), and optional keep flag. Records recent-renames.json for the HUD RENAMED badge and protects the Active-project 1-chat floor when closing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": { "type": "string", "description": "ANTIGRAVITY_CONVERSATION_ID." },
                    "status": {
                        "type": "string",
                        "enum": ["work", "plan", "chat", "todo", "hold", "info", "done", "closed"],
                        "description": "Lifecycle state."
                    },
                    "topic": { "type": "string", "description": "Optional short topic (<=28 chars). Omit on status transitions to keep the existing topic frozen." },
                    "keep": { "type": "boolean", "description": "Optional keep retention flag (exempt from auto-archive)." },
                    "no_archive": { "type": "boolean", "description": "When status='closed', keep unarchived if preserving a 1-chat floor." }
                },
                "required": ["conversation_id", "status"]
            },
            "_meta": {
                "ui": { "visibility": ["model", "app"] }
            }
        }),
        json!({
            "name": "set_hud",
            "title": "Show, Hide, or Minimize Desktop HUD",
            "description": "Show, hide, or collapse/expand the floating Desktop HUD (agy-hud.exe) directly from chat. Persists hud_enabled (and optional hud_minimized) and wakes or closes the HUD window immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": {
                        "type": "boolean",
                        "description": "True to show/launch the floating Desktop HUD, false to hide/quit it."
                    },
                    "minimized": {
                        "type": "boolean",
                        "description": "Optional: true for compact pill mode, false for full bar."
                    }
                },
                "required": ["enabled"]
            },
            "_meta": {
                "ui": { "visibility": ["model", "app"] }
            }
        }),
        json!({
            "name": "cockpit_config",
            "title": "Update AgyCockpit Settings & Project Overrides",
            "description": "App-only local config update (todos_path, todo_cap, auto_archive_done, close_triage_enabled, project color/name overrides).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "todos_path": { "type": "string" },
                    "todo_cap": { "type": "integer", "minimum": 5, "maximum": 200 },
                    "auto_archive_done": { "type": "boolean" },
                    "close_triage_enabled": { "type": "boolean" },
                    "projects": { "type": "array" }
                }
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_refresh",
            "title": "Refresh Cockpit",
            "description": "App-only live snapshot refresh and <15ms FTS5 search.",
            "inputSchema": {
                "type": "object",
                "properties": { "search_query": { "type": "string" } }
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_todos_refresh",
            "title": "Fast Refresh Todos (<2ms)",
            "description": "App-only <2ms zero-RPC Todos & Focus snapshot refresh.",
            "inputSchema": { "type": "object", "properties": {} },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_thread",
            "title": "Update Conversation State",
            "description": "App-only 1-click thread triage (toggle_pin, hold, todo, info, done, close, work, plan, archive, unarchive).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["toggle_pin", "hold", "todo", "info", "done", "close", "work", "plan", "archive", "unarchive"] }
                },
                "required": ["conversation_id", "action"]
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_close_triage",
            "title": "4-Hour Idle Close Triage",
            "description": "App-only batch close/archive or 4h snooze for >= 1h idle DONE & CHAT threads (1-chat floor protected).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["close_selected", "close_all", "snooze"] },
                    "conversation_ids": { "type": "array", "items": { "type": "string" } },
                    "snooze_hours": { "type": "integer" }
                },
                "required": ["op"]
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_sweep",
            "title": "Sweep >5h DONE Chats",
            "description": "App-only >5h DONE sweeper enforcing 1-chat floor on Active projects.",
            "inputSchema": { "type": "object", "properties": {} },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_token_burn_refresh",
            "title": "Refresh Live Carbon Slots & Token Burn",
            "description": "App-only incremental rescan of local Antigravity transcripts for active chats (10m / 1h / 4h view window), 10m Carbon Coordinator Slot Alarm, and token burn; optionally updates carbon_chat_cap or window_mins.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cap": { "type": "integer", "minimum": 1, "maximum": 10 },
                    "window_mins": { "type": "integer", "enum": [10, 60, 240] }
                }
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_resolve",
            "title": "Resolve ask_architect Card",
            "description": "App-only A/B/park/dismiss resolution waking any waiting agent oneshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ask_id": { "type": "string" },
                    "choice": { "type": "string", "enum": ["a", "b", "park", "dismiss"] },
                    "note": { "type": "string" }
                },
                "required": ["ask_id", "choice"]
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_todos",
            "title": "Mutate Cockpit Todos",
            "description": "App-only <20-cap TODOS.md and Active SIDETRACKS.md mutation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["read", "add", "check", "uncheck", "toggle_done", "edit", "drop", "promote_top", "clear_done"] },
                    "text": { "type": "string" },
                    "items": { "type": "array", "items": { "type": "string" } },
                    "item_id": { "type": "string" },
                    "match_text": { "type": "string" },
                    "top_focus": { "type": "boolean" },
                    "project": { "type": "string" },
                    "target_project_id": { "type": "string" }
                },
                "required": ["op"]
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_focus",
            "title": "Update Focus Anchor, Recharge Timer, or HUD",
            "description": "App-only North-Star Focus Anchor, +15m Finish Key timer, and Monitor-2 HUD toggle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["set_focus", "clear_focus", "timer_start", "timer_plus_15m", "timer_stop", "set_hud"] },
                    "text": { "type": "string" },
                    "project": { "type": "string" },
                    "minutes": { "type": "integer" },
                    "hud_enabled": { "type": "boolean" }
                },
                "required": ["op"]
            },
            "_meta": app_only_meta()
        }),
        json!({
            "name": "cockpit_project",
            "title": "Set Project Lifecycle",
            "description": "App-only Active/Parked project toggle with 1-chat sidebar anchor restoration.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agy_project_id": { "type": "string" },
                    "lifecycle": { "type": "string", "enum": ["active", "parked", "unused", "auto"] }
                },
                "required": ["agy_project_id", "lifecycle"]
            },
            "_meta": app_only_meta()
        }),
    ]
}

fn format_snapshot_summary(snap: &CockpitFullSnapshot) -> String {
    if let Some(note) = &snap.notice {
        return note.clone();
    }
    format!(
        "Cockpit live: {} pending ask(s), {} waiting chat(s), {} running, {}/{} todos, {} active / {} parked / {} unused projects ({} chats indexed).",
        snap.asks.len(),
        snap.waiting.len(),
        snap.running.len(),
        snap.todos.active_count,
        snap.todos.cap,
        snap.active_projects_count,
        snap.parked_projects_count,
        snap.unused_projects_count,
        snap.total_chats_indexed
    )
}

fn snapshot_to_mcp_result(snap: CockpitFullSnapshot) -> Result<Value, String> {
    let summary = format_snapshot_summary(&snap);
    let structured = serde_json::to_value(&snap).map_err(|e| e.to_string())?;
    Ok(json!({
        "content": [{ "type": "text", "text": summary }],
        "structuredContent": structured,
        "isError": false
    }))
}

fn todos_snapshot_to_mcp_result(snap: CockpitFullSnapshot) -> Result<Value, String> {
    let md = format_todos_markdown(&snap.todos);
    let structured = serde_json::to_value(&snap).map_err(|e| e.to_string())?;
    Ok(json!({
        "content": [{ "type": "text", "text": md }],
        "structuredContent": structured,
        "isError": false
    }))
}

pub fn format_ask_outcome_result(outcome: &AskArchitectOutcome) -> Value {
    let text = serde_json::to_string_pretty(outcome).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

pub async fn maybe_handle_async_ask_rpc(store: &CockpitStore, payload: &Value) -> Option<Value> {
    let obj = payload.as_object()?;
    if obj.get("method").and_then(Value::as_str)? != "tools/call" {
        return None;
    }
    let params = obj.get("params")?;
    if params.get("name").and_then(Value::as_str)? != "ask_architect" {
        return None;
    }
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let parsed: Result<AskArchitectRequest, _> = serde_json::from_value(args);
    let result = match parsed {
        Ok(req) => match ask_architect_async(store.clone(), req).await {
            Ok(outcome) => format_ask_outcome_result(&outcome),
            Err(e) => json!({
                "content": [{ "type": "text", "text": format!("Error: {e}") }],
                "isError": true
            }),
        },
        Err(e) => json!({
            "content": [{ "type": "text", "text": format!("Invalid ask_architect arguments: {e}") }],
            "isError": true
        }),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn dispatch_cockpit_tool(
    store: &CockpitStore,
    tool_name: &str,
    args: &Value,
) -> Result<Value, String> {
    match tool_name {
        "open_cockpit" | "open_projects" | "cockpit_refresh" => {
            let q = args.get("search_query").and_then(Value::as_str);
            store.build_cockpit_snapshot(q, None).and_then(snapshot_to_mcp_result)
        }
        "open_todos" | "cockpit_todos_refresh" => {
            store.build_fast_todos_snapshot(None).and_then(todos_snapshot_to_mcp_result)
        }
        "manage_todos" | "cockpit_todos" | "cockpit_todos_mutate" => {
            serde_json::from_value::<TodosMutateRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.mutate_cockpit_todos_and_emit(r))
                .and_then(todos_snapshot_to_mcp_result)
        }
        "set_chat_status" => serde_json::from_value::<crate::agy_hygiene::SetChatStatusRequest>(args.clone())
            .map_err(|e| e.to_string())
            .and_then(|r| store.set_chat_lifecycle_title(r))
            .map(|val| {
                let title = val.get("title").and_then(Value::as_str).unwrap_or("");
                let prev = val.get("prev_title").and_then(Value::as_str).unwrap_or("");
                let renamed = val
                    .get("renamed")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| crate::agy_radar_parse::topic_changed(prev, title));
                let msg = if renamed {
                    format!("RENAMED `{prev}` -> `{title}`")
                } else {
                    format!("OK `{title}`")
                };
                json!({
                    "content": [{ "type": "text", "text": msg }],
                    "structuredContent": val,
                    "isError": false
                })
            }),
        "cockpit_config" => serde_json::from_value::<crate::agy_cockpit::CockpitSeedRequest>(args.clone())
            .map_err(|e| e.to_string())
            .and_then(|r| {
                let _ = store.seed_cockpit_config(r)?;
                store.build_cockpit_snapshot(None, Some("Saved AgyCockpit settings".to_string()))
            })
            .and_then(snapshot_to_mcp_result),
        "cockpit_thread" | "cockpit_thread_action" => {
            serde_json::from_value::<ThreadMutationRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.mutate_cockpit_thread(r))
                .and_then(snapshot_to_mcp_result)
        }
        "cockpit_sweep" | "cockpit_sweep_done" => {
            store.sweep_stale_done_threads().and_then(snapshot_to_mcp_result)
        }
        "cockpit_token_burn_refresh" => {
            let cap_arg = args.get("cap").and_then(Value::as_u64);
            let win_arg = args.get("window_mins").and_then(Value::as_u64);
            let snap = match (cap_arg, win_arg) {
                (Some(cap), Some(win)) => store
                    .set_carbon_chat_cap(cap as usize)
                    .and_then(|_| store.set_active_window_mins(win)),
                (Some(cap), None) => store.set_carbon_chat_cap(cap as usize),
                (None, Some(win)) => store.set_active_window_mins(win),
                (None, None) => Ok(store.get_token_burn_snapshot(true)),
            };
            snap.and_then(|s| {
                let win_lbl = format_window_preset_short(s.guardrail.active_window_mins);
                let msg = format!(
                    "Active {} (≤{win_lbl}) • Carbon {}/{} (≤10m) • refreshed in {}ms",
                    s.guardrail.active_chats_10m,
                    s.guardrail.active_carbon_count,
                    s.guardrail.carbon_chat_cap,
                    s.scan_elapsed_ms
                );
                store.build_cockpit_snapshot(None, Some(msg))
            })
            .and_then(snapshot_to_mcp_result)
        }
        "cockpit_close_triage" => {
            serde_json::from_value::<CloseTriageActionRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.execute_close_triage(r))
                .and_then(snapshot_to_mcp_result)
        }
        "cockpit_resolve" | "cockpit_ask_resolve" => {
            serde_json::from_value::<AskResolveRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    let card = store.resolve_cockpit_ask(r)?;
                    let msg = format!("Resolved ask '{}' -> {}", card.question, card.status);
                    store.build_cockpit_snapshot(None, Some(msg))
                })
                .and_then(snapshot_to_mcp_result)
        }
        "set_main_project" => {
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let proj = args
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let focus = if clear {
                store.mutate_cockpit_focus(CockpitFocusOpRequest {
                    op: "clear_main_project".to_string(),
                    ..Default::default()
                })?
            } else if !proj.is_empty() {
                store.mutate_cockpit_focus(CockpitFocusOpRequest {
                    op: "set_main_project".to_string(),
                    project: proj.to_string(),
                    ..Default::default()
                })?
            } else {
                store.get_cockpit_focus_state()?
            };
            let msg = if focus.main_project_name.is_empty() && focus.main_project_id.is_empty() {
                if clear {
                    "Cleared Main Priority Project (all HUD Active Chats rows are neutral).".to_string()
                } else {
                    "No Main Priority Project is currently set.".to_string()
                }
            } else {
                let lbl = if focus.main_project_name.is_empty() {
                    focus.main_project_id.as_str()
                } else {
                    focus.main_project_name.as_str()
                };
                if !proj.is_empty() {
                    format!("★ Main Priority Project set to {lbl} (HUD Active Chats updated live).")
                } else {
                    format!("★ Current Main Priority Project: {lbl}")
                }
            };
            Ok(json!({
                "content": [{ "type": "text", "text": msg }],
                "structuredContent": {
                    "main_project_id": focus.main_project_id,
                    "main_project_name": focus.main_project_name
                },
                "isError": false
            }))
        }
        "set_hud" => {
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if let Some(mini) = args.get("minimized").and_then(Value::as_bool) {
                let _ = store.seed_cockpit_config(crate::agy_cockpit::CockpitSeedRequest {
                    hud_minimized: Some(mini),
                    ..Default::default()
                })?;
            }
            let focus = store.mutate_cockpit_focus(CockpitFocusOpRequest {
                op: "set_hud".to_string(),
                hud_enabled: Some(enabled),
                ..Default::default()
            })?;
            let state_lbl = if focus.hud_enabled {
                if focus.hud_minimized {
                    "shown (compact pill)"
                } else {
                    "shown (full bar)"
                }
            } else {
                "hidden / stopped"
            };
            Ok(json!({
                "content": [{ "type": "text", "text": format!("Desktop HUD is now {state_lbl}.") }],
                "structuredContent": focus,
                "isError": false
            }))
        }
        "cockpit_focus" | "cockpit_focus_timer" => {
            serde_json::from_value::<CockpitFocusOpRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    let _ = store.mutate_cockpit_focus(r)?;
                    store.build_fast_todos_snapshot(None)
                })
                .and_then(snapshot_to_mcp_result)
        }
        "cockpit_project" | "cockpit_project_state" => {
            serde_json::from_value::<ProjectLifecycleRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.set_cockpit_project_lifecycle(r))
                .and_then(snapshot_to_mcp_result)
        }
        "ask_architect" => serde_json::from_value::<AskArchitectRequest>(args.clone())
            .map_err(|e| e.to_string())
            .and_then(|req| proxy_stdio_ask_to_http(&req, store.port, &store.auth_token))
            .map(|outcome| format_ask_outcome_result(&outcome)),
        other => Err(format!("Unknown AgyCockpit tool '{other}'")),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

pub fn handle_mcp_payload(store: &CockpitStore, payload: Value) -> Option<Value> {
    if let Some(arr) = payload.as_array() {
        let mut out = Vec::new();
        for item in arr {
            if let Some(r) = handle_single_rpc(store, item) {
                out.push(r);
            }
        }
        return if out.is_empty() { None } else { Some(Value::Array(out)) };
    }
    handle_single_rpc(store, &payload)
}

fn handle_single_rpc(store: &CockpitStore, msg: &Value) -> Option<Value> {
    let obj = msg.as_object()?;
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") {
        return None;
    }
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-11-21");
            let negotiated = match client_ver {
                "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-21" => client_ver,
                _ => "2025-06-18",
            };
            Some(jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "agy-cockpit-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "Antigravity 3-Zone Cockpit MCP Apps: open_projects (Zone 1 full-page Projects Switchboard & <15ms FTS5 search), open_todos (Left-Sidebar & Side-Pane Todo Checklist App), manage_todos (MCP read/add/check/uncheck/edit todo checklist), open_cockpit (Zone 3 side-pane Attention Radar), and ask_architect (live Monitor-2 HUD & Radar Option A/B decision broker)."
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(id, json!({ "tools": build_cockpit_tool_schemas() }))),
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(id, -32602, "Missing tool 'name' in tools/call"));
            };
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match dispatch_cockpit_tool(store, tool_name, &args) {
                Ok(res) => Some(jsonrpc_ok(id, res)),
                Err(err_msg) => Some(jsonrpc_ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": format!("Error: {err_msg}") }],
                        "isError": true
                    }),
                )),
            }
        }
        "resources/list" => Some(jsonrpc_ok(id, list_mcp_resources(store.port))),
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            match read_mcp_resource(uri, store.port, &store.auth_token) {
                Ok(res) => Some(jsonrpc_ok(id, res)),
                Err(e) => Some(jsonrpc_error(id, -32602, &e)),
            }
        }
        "prompts/list" => Some(jsonrpc_ok(id, json!({ "prompts": [] }))),
        other => Some(jsonrpc_error(id, -32601, &format!("Method not found: {other}"))),
    }
}

pub fn run_stdio_mcp_loop(store: CockpitStore) -> Result<(), String> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_mcp_payload(&store, payload) {
            let out = serde_json::to_string(&resp).map_err(|e| e.to_string())?;
            writeln!(stdout, "{out}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn proxy_stdio_ask_to_http(
    req: &AskArchitectRequest,
    port: u16,
    auth_token: &str,
) -> Result<AskArchitectOutcome, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
        .map_err(|e| format!("AgyCockpit :{port} HTTP broker unreachable from stdio mode: {e}"))?;
    let wait_secs = req.timeout_secs.unwrap_or(90).clamp(2, 300) + 5;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(wait_secs)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let head = format!(
        "POST /api/cockpit/ask HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Agy-Token: {auth_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(&body))
        .map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    stream.take(512 * 1024).read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| format!("Malformed HTTP response from :{port}"))?;
    let headers = String::from_utf8_lossy(&raw[..split]);
    let decoded = decode_http_body(&headers, &raw[split + 4..]);
    serde_json::from_str::<AskArchitectOutcome>(&decoded)
        .map_err(|e| format!("Failed decoding :{port} ask response: {e} ({decoded})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_substitution_does_not_corrupt_bootstrap_js_identifiers() {
        let standalone = render_standalone_view_html("projects", "Projects Switchboard", 4320);
        assert!(standalone.contains(
            r#"window.AGY_BOOTSTRAP = { viewMode: "projects", serverPort: "4320", authToken: "" };"#
        ));
        for tok in [
            "{{AGY_VIEW_MODE}}",
            "{{AGY_VIEW_TITLE}}",
            "{{AGY_SERVER_PORT}}",
            "{{AGY_AUTH_TOKEN}}",
        ] {
            assert!(!standalone.contains(tok), "leftover token {tok}");
        }
        assert!(!standalone.contains("window.4320"));
        assert!(!standalone.contains("window.||"));
        assert!(!standalone.contains("window. ="));
        assert!(standalone.contains("<title>Projects Switchboard</title>"));

        let res = read_mcp_resource(RADAR_APP_URI, 4320, "0123456789abcdef0123456789abcdef").unwrap();
        let html = res["contents"][0]["text"].as_str().unwrap();
        assert!(html.contains(
            r#"window.AGY_BOOTSTRAP = { viewMode: "radar", serverPort: "4320", authToken: "0123456789abcdef0123456789abcdef" };"#
        ));
        for tok in [
            "{{AGY_VIEW_MODE}}",
            "{{AGY_VIEW_TITLE}}",
            "{{AGY_SERVER_PORT}}",
            "{{AGY_AUTH_TOKEN}}",
        ] {
            assert!(!html.contains(tok), "leftover token {tok}");
        }
        assert!(!html.contains("window.4320"));
        assert!(!html.contains("window.||"));
    }
}
