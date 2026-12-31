//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/mcp_schemas.rs
//!
//! 1. RESPONSIBILITY:
//!    - SEP-1865 Tri-View MCP App HTML resource renderer (`radar.html`, `projects.html`, `todos.html`) and JSON-Schema tool catalog for `agy-cockpit-mcp`.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `RADAR_APP_URI`, `PROJECTS_APP_URI`, `TODOS_APP_URI`, `render_standalone_view_html`, `list_mcp_resources`, `read_mcp_resource`, and `build_cockpit_tool_schemas`.
//!    - Excludes: JSON-RPC 2.0 request routing, stdio loop, and tool execution (`mcp_server.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Inject empty `authToken: ""` in standalone browser `/ui/*` HTML (`render_standalone_view_html`) so `auth.token` never leaks into browser DOMs (standalone views authenticate via `HttpOnly` cookie).
//!    - Restrict SEP-1865 `connectDomains` CSP strictly to `http://127.0.0.1:<port>` and `http://localhost:<port>`.
//! 4. DATA & MUTABILITY:
//!    - Pure read-only template substitution over bundled `include_str!("../assets/cockpit.html")` (or optional `AGY_COCKPIT_HTML` dev override).
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `template_substitution_does_not_corrupt_bootstrap_js_identifiers` unit tests.

use std::env;
use std::fs;

use serde_json::{Value, json};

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
                "description": "Dedicated interactive Todo Checklist App (Left Sidebar global + Side Pane aux_pane + inline chat): Top 3 Focus, Active Queue, and Recently Done backed by the single local TODOS.md, synced <2ms with MCP chats and Desktop HUD.",
                "mimeType": "text/html;profile=mcp-app",
                "_meta": meta
            }
        ]
    })
}

pub fn read_mcp_resource(uri: &str, port: u16, auth_token: &str) -> Result<Value, String> {
    let trimmed = uri.trim();
    let (canonical_uri, html) = match trimmed {
        RADAR_APP_URI => (
            trimmed,
            render_view_html("radar", "Attention Radar", port, auth_token),
        ),
        PROJECTS_APP_URI => (
            trimmed,
            render_view_html("projects", "Projects Switchboard", port, auth_token),
        ),
        TODOS_APP_URI => (
            trimmed,
            render_view_html("todos", "Todo Checklist", port, auth_token),
        ),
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
            "description": "Open the interactive Todo Checklist App (same as Projects: accessible full-page in the Left Sidebar, in the Side Pane, or driven from chat) and read the current <20-cap Top 3 Focus, Active Queue, and Recently Done checklist from TODOS.md.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": {
                        "type": "string",
                        "enum": ["all", "top", "queue", "done"],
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
            "description": "Read and control the live Todo Checklist from any Antigravity chat (<2ms atomic sync across the single local TODOS.md, the Todos MCP App, and the Monitor-2 HUD Todo Drawer). Use op='read' to inspect items & IDs, op='add' (text or items=[...]) to add tasks, op='check' / 'uncheck' / 'toggle_done' (by item_id or match_text) to tick checkboxes, op='edit' to update wording, op='promote_top' for Top 3 Focus, or op='drop' / 'clear_done'.",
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
                        "description": "Exact item ID from read output (e.g. 'todos::top::0', 'todos::queue::1', or 'todos::done::0')."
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
                    }
                }
            },
            "_meta": {
                "ui": { "visibility": ["model", "app"] }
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
            "description": "Update an Antigravity conversation's deterministic project color circle, lifecycle badge (WORK/PLAN/WAIT/CHAT/TODO/HOLD/INFO/DONE/CLOSED), frozen short topic (<=28 chars), and optional keep flag. Use status='wait' (❓[WAIT]) whenever ending a turn waiting on user reply; AgyCockpit auto-restores prior WORK/PLAN on reply.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": { "type": "string", "description": "ANTIGRAVITY_CONVERSATION_ID." },
                    "status": {
                        "type": "string",
                        "enum": ["work", "plan", "wait", "chat", "todo", "hold", "info", "done", "closed"],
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
            "description": "App-only 1-click thread triage (toggle_pin, hold, todo, info, done, close, work, plan, wait, archive, unarchive).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["toggle_pin", "hold", "todo", "info", "done", "close", "work", "plan", "wait", "archive", "unarchive"] }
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
            "title": "Refresh Live Frontier Slots & Token Burn",
            "description": "App-only incremental rescan of local Antigravity transcripts for active chats (10m / 1h / 4h view window), 10m Frontier Slot Alarm, and token burn; optionally updates frontier_chat_cap or window_mins.",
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
            "description": "App-only <20-cap TODOS.md mutation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["read", "add", "check", "uncheck", "toggle_done", "edit", "drop", "promote_top", "clear_done"] },
                    "text": { "type": "string" },
                    "items": { "type": "array", "items": { "type": "string" } },
                    "item_id": { "type": "string" },
                    "match_text": { "type": "string" },
                    "top_focus": { "type": "boolean" },
                    "project": { "type": "string" }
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

        let res = read_mcp_resource(RADAR_APP_URI, 4320, "0123456789abcdef0123456789abcdef")
            .unwrap();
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
