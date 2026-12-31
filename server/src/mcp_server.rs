//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/mcp_server.rs
//!
//! 1. RESPONSIBILITY:
//!    - JSON-RPC 2.0 Streamable HTTP (`/mcp`) and `--mcp` stdio protocol dispatcher executing `manage_todos`, `set_chat_status`, `set_main_project`, `set_hud`, `ask_architect`, and SEP-1865 app tools.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `handle_mcp_payload`, `maybe_handle_async_ask_rpc`, `dispatch_cockpit_tool`, `run_stdio_mcp_loop`, `proxy_stdio_ask_to_http`, and `format_ask_outcome_result`.
//!    - Excludes: SEP-1865 HTML view rendering and JSON-Schema tool definitions (`mcp_schemas.rs`, re-exported here).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Negotiate MCP `protocolVersion` (`2024-11-05`..`2025-11-21`), ignore `notifications/*` without emitting replies, and bound stdio HTTP proxy reads at `512 KiB`.
//!    - Never expose `ANTIGRAVITY_CSRF_TOKEN` or Google OAuth secrets in tool responses or `structuredContent`.
//! 4. DATA & MUTABILITY:
//!    - Dispatches stateless JSON-RPC requests against `CockpitStore` methods.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and MCP JSON-RPC protocol dispatch unit tests.

use std::io::{self, BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

use crate::agy_catalog::CockpitFullSnapshot;
use crate::agy_cockpit::{
    AskArchitectOutcome, AskArchitectRequest, AskResolveRequest, CockpitFocusOpRequest,
    ask_architect_async,
};
use crate::agy_hygiene::{
    CloseTriageActionRequest, ProjectLifecycleRequest, ThreadMutationRequest,
};
use crate::agy_todos::{TodosMutateRequest, format_todos_markdown};
use crate::agy_token_burn::format_window_preset_short;
use crate::antigravity_rpc::decode_http_body;
use crate::store::CockpitStore;

pub use crate::mcp_schemas::{
    build_cockpit_tool_schemas, list_mcp_resources, read_mcp_resource, render_standalone_view_html,
};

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
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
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
            store
                .build_cockpit_snapshot(q, None)
                .and_then(snapshot_to_mcp_result)
        }
        "open_todos" | "cockpit_todos_refresh" => store
            .build_fast_todos_snapshot(None)
            .and_then(todos_snapshot_to_mcp_result),
        "manage_todos" | "cockpit_todos" | "cockpit_todos_mutate" => {
            serde_json::from_value::<TodosMutateRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.mutate_cockpit_todos_and_emit(r))
                .and_then(todos_snapshot_to_mcp_result)
        }
        "set_chat_status" => {
            serde_json::from_value::<crate::agy_hygiene::SetChatStatusRequest>(args.clone())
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
                })
        }
        "cockpit_config" => {
            serde_json::from_value::<crate::agy_cockpit::CockpitSeedRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    let _ = store.seed_cockpit_config(r)?;
                    store.build_cockpit_snapshot(
                        None,
                        Some("Saved AgyCockpit settings".to_string()),
                    )
                })
                .and_then(snapshot_to_mcp_result)
        }
        "cockpit_thread" | "cockpit_thread_action" => {
            serde_json::from_value::<ThreadMutationRequest>(args.clone())
                .map_err(|e| e.to_string())
                .and_then(|r| store.mutate_cockpit_thread(r))
                .and_then(snapshot_to_mcp_result)
        }
        "cockpit_sweep" | "cockpit_sweep_done" => store
            .sweep_stale_done_threads()
            .and_then(snapshot_to_mcp_result),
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
                    "Active {} (≤{win_lbl}) • Frontier {}/{} (≤10m) • refreshed in {}ms",
                    s.guardrail.active_chats_10m,
                    s.guardrail.active_carbon_count,
                    s.guardrail.carbon_chat_cap,
                    s.scan_elapsed_ms
                );
                store.build_cockpit_snapshot(None, Some(msg))
            })
            .and_then(snapshot_to_mcp_result)
        }
        "cockpit_close_triage" => serde_json::from_value::<CloseTriageActionRequest>(args.clone())
            .map_err(|e| e.to_string())
            .and_then(|r| store.execute_close_triage(r))
            .and_then(snapshot_to_mcp_result),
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
                    "Cleared Main Priority Project (all HUD Active Chats rows are neutral)."
                        .to_string()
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
                    format!(
                        "★ Main Priority Project set to {lbl} (HUD Active Chats updated live)."
                    )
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
        return if out.is_empty() {
            None
        } else {
            Some(Value::Array(out))
        };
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
                    "instructions": "AgyCockpit 3-Zone MCP Apps: open_projects (Zone 1 full-page Projects Switchboard & <15ms FTS5 search), open_todos (Left-Sidebar & Side-Pane Todo Checklist App), manage_todos (MCP read/add/check/uncheck/edit todo checklist), open_cockpit (Zone 3 side-pane Attention Radar), and set_chat_status (lifecycle badges including status='wait' for ❓[WAIT] when waiting on user reply)."
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(id, json!({ "tools": build_cockpit_tool_schemas() }))),
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(id, -32602, "Missing tool 'name' in tools/call"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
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
        other => Some(jsonrpc_error(
            id,
            -32601,
            &format!("Method not found: {other}"),
        )),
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
    stream
        .take(512 * 1024)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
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
    fn mcp_initialize_and_notifications_follow_jsonrpc_contract() {
        let dir = std::env::temp_dir().join(format!("agy_mcp_rpc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();

        let init_resp = handle_mcp_payload(
            &store,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-11-21" }
            }),
        )
        .unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-21");

        let notif_resp = handle_mcp_payload(
            &store,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        );
        assert!(notif_resp.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
