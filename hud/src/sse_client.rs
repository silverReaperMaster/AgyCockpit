//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/sse_client.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Portable loopback `127.0.0.1` HTTP/1.1 client, `~/.agy-cockpit/hud_state.json` snapshot loader, optimistic UI state staging, and background mutation dispatchers.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::{env, fs, io, net, path, sync, thread, time}, serde_json, crate::state_types, crate::platform
//!    - Prohibits: windows crate, raw Win32 FFI, server/**, tokio, axum, webview runtimes, unsafe blocks
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Connect strictly to `127.0.0.1:<port>` with bounded response reads (`.take(512 * 1024)`) and local `X-Agy-Token` authentication; delegate OS file-watching and window wakeups to `crate::platform`.
//!    - Never:     Never block the UI thread on network I/O, never read or transmit OAuth/CSRF secrets, and never use `.unwrap()` / `.expect()` outside `#[cfg(test)]`.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `ACTIVE_SERVER_PORT`, position/minimize sequence counters, and background HTTP action worker threads.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

#![cfg_attr(not(windows), allow(dead_code))]

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::json;

pub use crate::state_types::*;

static ACTIVE_SERVER_PORT: AtomicU16 = AtomicU16::new(DEFAULT_SERVER_PORT);
static POS_SAVE_SEQ: AtomicU64 = AtomicU64::new(1);
static MIN_SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn set_server_port(port: u16) {
    if port != 0 {
        ACTIVE_SERVER_PORT.store(port, Ordering::Release);
    }
}

pub fn current_server_port() -> u16 {
    ACTIVE_SERVER_PORT.load(Ordering::Acquire)
}

pub fn init_server_port_from_env() {
    if let Ok(raw) = env::var("AGY_COCKPIT_PORT")
        && let Ok(p) = raw.trim().parse::<u16>()
        && p != 0
    {
        set_server_port(p);
    }
}

fn load_auth_token() -> String {
    let dir = default_hud_state_path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::read_to_string(dir.join("auth.token"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn decode_http_body(headers: &str, raw_body: &[u8]) -> String {
    let is_chunked = headers.lines().any(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
    });
    if !is_chunked {
        return String::from_utf8_lossy(raw_body).trim().to_string();
    }
    let mut out = Vec::with_capacity(raw_body.len());
    let mut cur = 0usize;
    while cur < raw_body.len() {
        let Some(crlf) = raw_body[cur..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let sz_line = String::from_utf8_lossy(&raw_body[cur..cur + crlf]);
        let hex = sz_line.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex, 16) else {
            break;
        };
        cur += crlf + 2;
        if len == 0 {
            break;
        }
        let end = (cur + len).min(raw_body.len());
        out.extend_from_slice(&raw_body[cur..end]);
        cur = (end + 2).min(raw_body.len());
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

fn parse_http_status_code(headers: &str) -> Result<u16, String> {
    let status_line = headers
        .lines()
        .next()
        .ok_or_else(|| "Empty HTTP response".to_string())?;
    let code_str = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| format!("Malformed HTTP status line: {status_line}"))?;
    code_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid HTTP status code: {code_str}"))
}

fn extract_http_error_detail(status: u16, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = v.get("error").and_then(|e| e.as_str())
        && !msg.trim().is_empty()
    {
        return format!("HTTP {status}: {}", msg.trim());
    }
    let snippet: String = body.trim().chars().take(120).collect();
    if snippet.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {snippet}")
    }
}

fn format_hud_err_feedback(err: &str) -> String {
    let clean = err.trim();
    if clean.contains("connect error") || clean.contains("timed out") {
        format!("⚠ :{} offline or unreachable", current_server_port())
    } else {
        let short: String = clean.chars().take(90).collect();
        format!("⚠ {short}")
    }
}

fn mark_disconnected_if_transport_err(guard: &mut HudRuntimeState, err: &str) {
    if err.contains("connect error") || err.contains("timed out") {
        guard.connected = false;
    }
}

pub fn http_request(
    method: &str,
    path: &str,
    json_body: Option<&serde_json::Value>,
) -> Result<String, String> {
    http_request_with_timeout(method, path, json_body, 1800)
}

pub fn http_request_with_timeout(
    method: &str,
    path: &str,
    json_body: Option<&serde_json::Value>,
    read_timeout_ms: u64,
) -> Result<String, String> {
    http_request_to_port(
        current_server_port(),
        method,
        path,
        json_body,
        read_timeout_ms,
    )
}

pub(crate) fn http_request_to_port(
    port: u16,
    method: &str,
    path: &str,
    json_body: Option<&serde_json::Value>,
    read_timeout_ms: u64,
) -> Result<String, String> {
    let token = load_auth_token();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|e| format!(":{port} connect error: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(read_timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1200)));

    let body_bytes = json_body
        .map(|v| serde_json::to_vec(v).unwrap_or_default())
        .unwrap_or_default();
    let auth_hdr = if token.is_empty() {
        String::new()
    } else {
        format!("X-Agy-Token: {token}\r\n")
    };
    let req = if json_body.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_hdr}Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body_bytes.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth_hdr}Connection: close\r\n\r\n"
        )
    };
    stream
        .write_all(req.as_bytes())
        .and_then(|()| {
            if body_bytes.is_empty() {
                Ok(())
            } else {
                stream.write_all(&body_bytes)
            }
        })
        .map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    stream
        .take(512 * 1024)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response".to_string())?;
    let headers = String::from_utf8_lossy(&raw[..split]);
    let status = parse_http_status_code(&headers)?;
    let body = decode_http_body(&headers, &raw[split + 4..]);
    if !(200..300).contains(&status) {
        return Err(extract_http_error_detail(status, &body));
    }
    Ok(body)
}

pub fn default_hud_state_path() -> PathBuf {
    if let Ok(custom) = env::var("AGY_COCKPIT_HUD_STATE")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom.trim());
    }
    if let Ok(db) = env::var("AGY_COCKPIT_DB")
        && !db.trim().is_empty()
        && let Some(parent) = Path::new(db.trim()).parent()
    {
        return parent.join("hud_state.json");
    }
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".agy-cockpit").join("hud_state.json")
}

fn read_hud_state_from_disk(path: &Path) -> Result<HudSnapshotDto, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        match fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|txt| serde_json::from_str::<HudSnapshotDto>(&txt).map_err(|e| e.to_string()))
        {
            Ok(snap) => return Ok(snap),
            Err(e) => {
                last_err = e;
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(12));
                }
            }
        }
    }
    Err(last_err)
}

pub(crate) fn apply_snapshot_preserving_pending_pos(
    guard: &mut HudRuntimeState,
    mut snap: HudSnapshotDto,
) {
    if snap.server_port != 0 {
        set_server_port(snap.server_port);
    }
    if let Some((_, px, py)) = guard.pending_hud_pos {
        snap.focus.hud_x = px;
        snap.focus.hud_y = py;
    }
    if let Some((_, pm)) = guard.pending_hud_minimized {
        snap.focus.hud_minimized = pm;
    }
    guard.connected = true;
    guard.active_chats = snap.active_chats.clone();
    guard.unread_chats = snap.unread_chats.clone();
    guard.waiting_chats = snap.waiting_chats.clone();
    guard.snapshot = snap;
}

pub fn refresh_snapshot_into(shared: &SharedHudState) -> bool {
    let state_path = default_hud_state_path();
    if state_path.is_file()
        && let Ok(snap) = read_hud_state_from_disk(&state_path)
    {
        if let Ok(mut guard) = shared.lock() {
            apply_snapshot_preserving_pending_pos(&mut guard, snap);
        }
        return true;
    }

    match http_request("GET", "/api/cockpit/hud", None)
        .and_then(|txt| serde_json::from_str::<HudSnapshotDto>(&txt).map_err(|e| e.to_string()))
    {
        Ok(snap) => {
            if let Ok(mut guard) = shared.lock() {
                apply_snapshot_preserving_pending_pos(&mut guard, snap);
            }
            true
        }
        Err(_) => {
            if let Ok(mut guard) = shared.lock() {
                guard.connected = false;
            }
            false
        }
    }
}

pub(crate) fn flush_pending_hud_pos(shared: &SharedHudState) {
    let pending = shared.lock().ok().and_then(|g| g.pending_hud_pos);
    if let Some((seq, px, py)) = pending
        && http_request(
            "POST",
            "/api/cockpit/config",
            Some(&json!({ "hud_x": px, "hud_y": py })),
        )
        .is_ok()
        && let Ok(mut g) = shared.lock()
        && g.pending_hud_pos.map(|p| p.0) == Some(seq)
    {
        g.pending_hud_pos = None;
    }
}

pub(crate) fn prepare_watcher_startup(
    shared: &SharedHudState,
    window_token: usize,
    handoff: bool,
) -> bool {
    let mut startup_enable_pending = !handoff;
    if startup_enable_pending {
        let _ = refresh_snapshot_into(shared);
        if let Ok(mut guard) = shared.lock() {
            guard.snapshot.focus.hud_enabled = true;
        }
        crate::platform::notify_hud_refresh(window_token);

        let enable_ok = http_request(
            "POST",
            "/api/cockpit/focus",
            Some(&json!({ "op": "set_hud", "hud_enabled": true })),
        )
        .is_ok();
        flush_pending_hud_pos(shared);
        let _ = refresh_snapshot_into(shared);
        if enable_ok
            && shared
                .lock()
                .ok()
                .is_some_and(|g| g.snapshot.focus.hud_enabled)
        {
            startup_enable_pending = false;
        } else if let Ok(mut guard) = shared.lock() {
            guard.snapshot.focus.hud_enabled = true;
        }
        crate::platform::notify_hud_refresh(window_token);
    } else {
        flush_pending_hud_pos(shared);
        let _ = refresh_snapshot_into(shared);
        crate::platform::notify_hud_refresh(window_token);
    }
    startup_enable_pending
}

/// Reloads `hud_state.json` after a directory-change wakeup. Returns `true` when the watcher thread should exit.
pub(crate) fn handle_hud_state_reload(
    shared: &SharedHudState,
    window_token: usize,
    startup_enable_pending: &mut bool,
) -> bool {
    let _ = refresh_snapshot_into(shared);
    if *startup_enable_pending {
        if let Ok(mut g) = shared.lock() {
            if g.connected && g.snapshot.focus.hud_enabled {
                *startup_enable_pending = false;
            } else {
                g.snapshot.focus.hud_enabled = true;
            }
        }
        crate::platform::notify_hud_refresh(window_token);
        return false;
    }
    let should_quit = shared
        .lock()
        .ok()
        .is_some_and(|g| g.connected && !g.snapshot.focus.hud_enabled);
    if should_quit {
        crate::platform::notify_hud_quit(window_token);
        return true;
    }
    crate::platform::notify_hud_refresh(window_token);
    false
}

/// Spawns the OS-native zero-polling watcher on `~/.agy-cockpit/hud_state.json`.
pub fn spawn_sse_watcher(shared: SharedHudState, window_token: usize, handoff: bool) {
    crate::platform::spawn_state_file_watcher(shared, window_token, handoff);
}

pub fn fire_ask_resolution(
    shared: SharedHudState,
    window_token: usize,
    ask_id: String,
    choice: &'static str,
    is_hygiene: bool,
) {
    thread::spawn(move || {
        let label = if is_hygiene {
            match choice {
                "a" => "✓ Closed idle threads & archived",
                _ => "Snoozed close-triage for 4h",
            }
        } else {
            match choice {
                "a" => "✓ Sent Option A to agent",
                "b" => "✓ Sent Option B to agent",
                "dismiss" => "✓ Dismissed parked ask",
                _ => "Parked ask in Cockpit",
            }
        };
        let res = http_request_with_timeout(
            "POST",
            "/api/cockpit/ask/resolve",
            Some(&json!({ "ask_id": ask_id, "choice": choice })),
            15_000,
        );
        if res.is_ok() {
            let _ = refresh_snapshot_into(&shared);
        }
        if let Ok(mut g) = shared.lock() {
            match res {
                Ok(_) => {
                    g.last_feedback = label.to_string();
                    g.feedback_until_tick = 4;
                }
                Err(err) => {
                    mark_disconnected_if_transport_err(&mut g, &err);
                    g.last_feedback = format_hud_err_feedback(&err);
                    g.feedback_until_tick = 5;
                }
            }
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn fire_close_triage_selected(
    shared: SharedHudState,
    window_token: usize,
    conversation_ids: Vec<String>,
) {
    thread::spawn(move || {
        let count = conversation_ids.len();
        let res = http_request_with_timeout(
            "POST",
            "/api/cockpit/close_triage",
            Some(&json!({
                "op": "close_selected",
                "conversation_ids": conversation_ids,
            })),
            15_000,
        );
        if res.is_ok() {
            let _ = refresh_snapshot_into(&shared);
        }
        if let Ok(mut g) = shared.lock() {
            match res {
                Ok(_) => {
                    g.last_feedback = format!("✓ Closed & archived {count} thread(s)");
                    g.feedback_until_tick = 4;
                }
                Err(err) => {
                    mark_disconnected_if_transport_err(&mut g, &err);
                    g.last_feedback = format_hud_err_feedback(&err);
                    g.feedback_until_tick = 5;
                }
            }
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn fire_set_active_chats_window(
    shared: SharedHudState,
    window_token: usize,
    window_mins: u64,
) {
    thread::spawn(move || {
        let res = http_request(
            "POST",
            "/api/cockpit/token_burn/window",
            Some(&json!({ "window_mins": window_mins })),
        );
        let _ = refresh_snapshot_into(&shared);
        if res.is_err()
            && let Ok(mut g) = shared.lock()
        {
            g.last_feedback = format!(
                "⚠ Window update failed (:{} offline)",
                current_server_port()
            );
            g.feedback_until_tick = 3;
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn fire_focus_op(
    shared: SharedHudState,
    window_token: usize,
    payload: serde_json::Value,
    feedback: &'static str,
) {
    thread::spawn(move || {
        let res = http_request("POST", "/api/cockpit/focus", Some(&payload));
        if res.is_ok() {
            let _ = refresh_snapshot_into(&shared);
        }
        if let Ok(mut g) = shared.lock() {
            match res {
                Ok(_) if !feedback.is_empty() => {
                    g.last_feedback = feedback.to_string();
                    g.feedback_until_tick = 3;
                }
                Ok(_) => {}
                Err(err) => {
                    mark_disconnected_if_transport_err(&mut g, &err);
                    g.last_feedback = format_hud_err_feedback(&err);
                    g.feedback_until_tick = 4;
                }
            }
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

/// Requests a single-use 30s browser launch URL from `:4320` so the HUD opens standalone views
/// without exposing `auth.token` in browser URLs or history.
pub fn request_ui_launch_url(view: &str) -> Result<String, String> {
    let raw = http_request(
        "POST",
        "/api/cockpit/ui_ticket",
        Some(&json!({ "view": view })),
    )?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("Invalid ui_ticket JSON: {e}"))?;
    let url = parsed
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") {
        Ok(url.to_string())
    } else {
        Err("Unexpected ui_ticket launch URL".to_string())
    }
}

pub fn fire_config_op(
    shared: SharedHudState,
    window_token: usize,
    payload: serde_json::Value,
    feedback: &'static str,
) {
    thread::spawn(move || {
        let res = http_request("POST", "/api/cockpit/config", Some(&payload));
        if res.is_ok() {
            let _ = refresh_snapshot_into(&shared);
        }
        if let Ok(mut g) = shared.lock() {
            match res {
                Ok(_) if !feedback.is_empty() => {
                    g.last_feedback = feedback.to_string();
                    g.feedback_until_tick = 3;
                }
                Ok(_) => {}
                Err(err) => {
                    mark_disconnected_if_transport_err(&mut g, &err);
                    g.last_feedback = format_hud_err_feedback(&err);
                    g.feedback_until_tick = 4;
                }
            }
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn stage_local_hud_pos(shared: &SharedHudState, x: i32, y: i32) -> u64 {
    let seq = POS_SAVE_SEQ.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut g) = shared.lock() {
        g.snapshot.focus.hud_pos_configured = true;
        g.snapshot.focus.hud_x = x;
        g.snapshot.focus.hud_y = y;
        g.pending_hud_pos = Some((seq, x, y));
    }
    seq
}

pub fn fire_hud_position(shared: SharedHudState, window_token: usize, seq: u64, x: i32, y: i32) {
    thread::spawn(move || {
        if http_request(
            "POST",
            "/api/cockpit/config",
            Some(&json!({ "hud_x": x, "hud_y": y })),
        )
        .is_ok()
            && let Ok(mut g) = shared.lock()
            && g.pending_hud_pos.map(|p| p.0) == Some(seq)
        {
            g.pending_hud_pos = None;
        }
        let _ = refresh_snapshot_into(&shared);
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn stage_and_fire_hud_minimized(
    shared: SharedHudState,
    window_token: usize,
    minimized: bool,
) {
    let seq = MIN_SAVE_SEQ.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut g) = shared.lock() {
        g.snapshot.focus.hud_minimized = minimized;
        g.pending_hud_minimized = Some((seq, minimized));
    }
    thread::spawn(move || {
        if http_request(
            "POST",
            "/api/cockpit/config",
            Some(&json!({ "hud_minimized": minimized })),
        )
        .is_ok()
            && let Ok(mut g) = shared.lock()
            && g.pending_hud_minimized.map(|p| p.0) == Some(seq)
        {
            g.pending_hud_minimized = None;
        }
        let _ = refresh_snapshot_into(&shared);
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn optimistic_toggle_todo(shared: &SharedHudState, item_id: &str) {
    let Ok(mut guard) = shared.lock() else {
        return;
    };
    let td = &mut guard.snapshot.todos;
    if let Some(pos) = td.top_focus.iter().position(|i| i.id == item_id) {
        let mut it = td.top_focus.remove(pos);
        it.done = true;
        it.top_focus = false;
        td.recent_done.insert(0, it);
        td.active_count = td.top_focus.len() + td.queue.len();
    } else if let Some(pos) = td.queue.iter().position(|i| i.id == item_id) {
        let mut it = td.queue.remove(pos);
        it.done = true;
        td.recent_done.insert(0, it);
        td.active_count = td.top_focus.len() + td.queue.len();
    } else if let Some(pos) = td.recent_done.iter().position(|i| i.id == item_id) {
        let mut it = td.recent_done.remove(pos);
        it.done = false;
        td.queue.insert(0, it);
        td.active_count = td.top_focus.len() + td.queue.len();
    }
}

pub fn fire_todo_op(
    shared: SharedHudState,
    window_token: usize,
    payload: serde_json::Value,
    feedback: &'static str,
) {
    if payload.get("op").and_then(|v| v.as_str()) == Some("toggle_done")
        && let Some(item_id) = payload.get("item_id").and_then(|v| v.as_str())
    {
        optimistic_toggle_todo(&shared, item_id);
        crate::platform::notify_hud_refresh(window_token);
    }
    thread::spawn(move || {
        let res = http_request("POST", "/api/cockpit/todos", Some(&payload));
        let _ = refresh_snapshot_into(&shared);
        if let Ok(mut g) = shared.lock() {
            if res.is_err() {
                g.last_feedback = format!(
                    "⚠ Todo update failed (:{} cap or offline)",
                    current_server_port()
                );
                g.feedback_until_tick = 3;
            } else if !feedback.is_empty() {
                g.last_feedback = feedback.to_string();
                g.feedback_until_tick = 2;
            }
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

pub fn fire_quick_todo(shared: SharedHudState, window_token: usize, text: String) {
    thread::spawn(move || {
        let clean = text.trim().to_string();
        if clean.is_empty() {
            return;
        }
        let res = http_request(
            "POST",
            "/api/cockpit/todos",
            Some(&json!({ "op": "add", "text": clean, "top_focus": false })),
        );
        let _ = refresh_snapshot_into(&shared);
        if let Ok(mut g) = shared.lock() {
            g.last_feedback = if res.is_ok() {
                "✓ Saved spark to TODOS.md".to_string()
            } else {
                format!("⚠ Todo cap reached or :{} offline", current_server_port())
            };
            g.feedback_until_tick = 4;
        }
        crate::platform::notify_hud_refresh(window_token);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_pos_preserved_against_stale_snapshot_until_cleared() {
        let mut st = HudRuntimeState {
            pending_hud_pos: Some((7, 120, 0)),
            ..HudRuntimeState::default()
        };

        let stale = HudSnapshotDto {
            server_port: 4320,
            focus: HudFocusDto {
                hud_x: 2576,
                hud_y: 48,
                ..HudFocusDto::default()
            },
            ..HudSnapshotDto::default()
        };
        apply_snapshot_preserving_pending_pos(&mut st, stale);
        assert!(st.connected);
        assert_eq!((st.snapshot.focus.hud_x, st.snapshot.focus.hud_y), (120, 0));

        st.pending_hud_pos = None;
        let fresh = HudSnapshotDto {
            server_port: 4320,
            focus: HudFocusDto {
                hud_x: 0,
                hud_y: 0,
                ..HudFocusDto::default()
            },
            ..HudSnapshotDto::default()
        };
        apply_snapshot_preserving_pending_pos(&mut st, fresh);
        assert_eq!((st.snapshot.focus.hud_x, st.snapshot.focus.hud_y), (0, 0));
    }

    #[test]
    fn decode_http_body_handles_chunked_and_plain_payloads() {
        assert_eq!(decode_http_body("Content-Length: 2\r\n", b"ok\n"), "ok");
        let chunked = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(
            decode_http_body("Transfer-Encoding: chunked\r\n", chunked),
            "hello world"
        );
    }

    #[test]
    fn http_request_enforces_2xx_status_and_surfaces_json_error_detail() {
        use std::net::TcpListener;

        for (status_line, body, expect_ok, expect_substr) in [
            ("200 OK", r#"{"ok":true}"#, true, r#"{"ok":true}"#),
            (
                "400 Bad Request",
                r#"{"error":"LS not paired yet"}"#,
                false,
                "HTTP 400: LS not paired yet",
            ),
            ("401 Unauthorized", "unauthorized", false, "HTTP 401"),
            (
                "500 Internal Server Error",
                r#"{"error":"boom"}"#,
                false,
                "HTTP 500: boom",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let srv = thread::spawn(move || {
                if let Ok((mut s, _)) = listener.accept() {
                    let mut req_buf = [0u8; 2048];
                    let _ = s.read(&mut req_buf);
                    let _ = s.write_all(resp.as_bytes());
                }
            });
            let res = http_request_to_port(port, "POST", "/api/cockpit/ask/resolve", None, 1500);
            let _ = srv.join();
            if expect_ok {
                assert_eq!(res.unwrap(), expect_substr);
            } else {
                let err = res.unwrap_err();
                assert!(
                    err.contains(expect_substr),
                    "expected '{expect_substr}' in '{err}'"
                );
            }
        }
    }
}
