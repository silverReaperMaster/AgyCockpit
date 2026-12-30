//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/src/sse_client.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Loopback HTTP/1.1 + Server-Sent Events (`:4320/api/events` & `/api/cockpit/*`) client synchronizing Desktop HUD state without blocking the Win32 UI thread.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Maintain WS_EX_NOACTIVATE and MA_NOACTIVATE so Monitor-1 apps and games never lose keyboard or mouse focus.
//!    - Do:        Guard single-instance execution via CreateMutexW Local\AgyCockpitMonitor2HudSingleton.
//!    - Never:     Never pull axum, tokio, or server crate dependencies into hud/.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::win32_ffi::{
    CloseHandle, CreateFileW, DWORD, ERROR_NOTIFY_ENUM_DIR, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetLastError,
    HWND, INVALID_HANDLE_VALUE, OPEN_EXISTING, PostMessageW, ReadDirectoryChangesW,
    WM_APP_QUIT, WM_APP_REFRESH,
};

const DEFAULT_SERVER_PORT: u16 = 4320;
static ACTIVE_SERVER_PORT: std::sync::atomic::AtomicU16 =
    std::sync::atomic::AtomicU16::new(DEFAULT_SERVER_PORT);

pub fn set_server_port(port: u16) {
    if port != 0 {
        ACTIVE_SERVER_PORT.store(port, std::sync::atomic::Ordering::Release);
    }
}

pub fn current_server_port() -> u16 {
    ACTIVE_SERVER_PORT.load(std::sync::atomic::Ordering::Acquire)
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
    #[serde(default = "default_hud_x")]
    pub hud_x: i32,
    #[serde(default = "default_hud_y")]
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
            hud_x: default_hud_x(),
            hud_y: default_hud_y(),
        }
    }
}

fn default_hud_x() -> i32 {
    0
}
fn default_hud_y() -> i32 {
    0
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
        if low.starts_with("option a") || low == "a" || low.starts_with("a ") || low.starts_with("a:") || low.starts_with("a—") || low.starts_with("a-") {
            Some("a")
        } else if low.starts_with("option b") || low == "b" || low.starts_with("b ") || low.starts_with("b:") || low.starts_with("b—") || low.starts_with("b-") {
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

fn default_todo_cap() -> usize {
    20
}
fn default_top_cap() -> usize {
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
    #[serde(default)]
    pub is_carbon: bool,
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
    #[serde(default)]
    pub is_carbon: bool,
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
    #[serde(default)]
    pub active_carbon_count: usize,
    #[serde(default)]
    pub carbon_chat_cap: usize,
    #[serde(default)]
    pub active_chats_10m: usize,
    #[serde(default)]
    pub active_window_mins: u64,
    #[serde(default)]
    pub active_chat_names: Vec<String>,
    #[serde(default)]
    pub active_carbon_names: Vec<String>,
    #[serde(default)]
    pub carbon_24h_weight_pct: f64,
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
    #[serde(default)]
    pub is_carbon: bool,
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
    #[serde(default)]
    pub is_carbon: bool,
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
                focus: HudFocusDto::default(),
                asks: Vec::new(),
                todos: HudTodosSnapshotDto::default(),
                token_burn: None,
                active_chats: Vec::new(),
                unread_count: 0,
                unread_chats: Vec::new(),
                waiting_count: 0,
                waiting_chats: Vec::new(),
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

static POS_SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static MIN_SAVE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub type SharedHudState = Arc<Mutex<HudRuntimeState>>;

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

pub fn http_request(method: &str, path: &str, json_body: Option<&serde_json::Value>) -> Result<String, String> {
    let port = current_server_port();
    let token = load_auth_token();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|e| format!(":{port} connect error: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1800)));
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
    stream.take(512 * 1024).read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "Malformed HTTP response".to_string())?;
    let headers = String::from_utf8_lossy(&raw[..split]);
    Ok(decode_http_body(&headers, &raw[split + 4..]))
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

fn apply_snapshot_preserving_pending_pos(guard: &mut HudRuntimeState, mut snap: HudSnapshotDto) {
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

    // HTTP fallback only when hud_state.json has not been materialized yet.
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

fn flush_pending_hud_pos(shared: &SharedHudState) {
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

fn notify_hwnd(hwnd_bits: usize) {
    if hwnd_bits != 0 {
        unsafe {
            let _ = PostMessageW(hwnd_bits as HWND, WM_APP_REFRESH, 0, 0);
        }
    }
}

#[repr(C, align(4))]
struct NotifyBuf([u8; 8192]);

fn parse_notify_filenames(buf: &[u8], returned: usize) -> Vec<String> {
    let mut out = Vec::new();
    let max_len = returned.min(buf.len());
    let mut offset = 0usize;
    while offset + 12 <= max_len {
        let next_offset = u32::from_le_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        let name_byte_len = u32::from_le_bytes([
            buf[offset + 8],
            buf[offset + 9],
            buf[offset + 10],
            buf[offset + 11],
        ]) as usize;
        let name_start = offset + 12;
        if name_start + name_byte_len > max_len {
            break;
        }
        if name_byte_len >= 2 && name_byte_len.is_multiple_of(2) {
            let u16_count = name_byte_len / 2;
            let mut units = Vec::with_capacity(u16_count);
            for i in 0..u16_count {
                units.push(u16::from_le_bytes([
                    buf[name_start + i * 2],
                    buf[name_start + i * 2 + 1],
                ]));
            }
            out.push(String::from_utf16_lossy(&units));
        }
        if next_offset == 0 {
            break;
        }
        offset = match offset.checked_add(next_offset) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }
    out
}

fn to_wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Watches `~/.agy-cockpit/hud_state.json` via Win32 `ReadDirectoryChangesW` (0 idle wakeups/hr, zero persistent SSE socket).
pub fn spawn_sse_watcher(shared: SharedHudState, hwnd_bits: usize, handoff: bool) {
    thread::spawn(move || {
        let state_path = default_hud_state_path();
        let watch_dir = state_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let target_fname = state_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hud_state.json")
            .to_ascii_lowercase();

        // Only explicit cold user launch forces hud_enabled=true; hotswap preserves current preference.
        let mut startup_enable_pending = !handoff;
        if startup_enable_pending {
            let _ = refresh_snapshot_into(&shared);
            if let Ok(mut guard) = shared.lock() {
                guard.snapshot.focus.hud_enabled = true;
            }
            notify_hwnd(hwnd_bits);

            let enable_ok = http_request(
                "POST",
                "/api/cockpit/focus",
                Some(&json!({ "op": "set_hud", "hud_enabled": true })),
            )
            .is_ok();
            flush_pending_hud_pos(&shared);
            let _ = refresh_snapshot_into(&shared);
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
            notify_hwnd(hwnd_bits);
        } else {
            flush_pending_hud_pos(&shared);
            let _ = refresh_snapshot_into(&shared);
            notify_hwnd(hwnd_bits);
        }

        let notify_mask =
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        let mut buf = NotifyBuf([0u8; 8192]);

        loop {
            if !watch_dir.is_dir() {
                let _ = fs::create_dir_all(&watch_dir);
                thread::sleep(Duration::from_secs(2));
                continue;
            }
            let wide = to_wide_path(&watch_dir);
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    null_mut(),
                )
            };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                thread::sleep(Duration::from_secs(2));
                continue;
            }

            loop {
                let mut returned: DWORD = 0;
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        handle,
                        buf.0.as_mut_ptr().cast(),
                        buf.0.len() as DWORD,
                        0,
                        notify_mask,
                        &mut returned,
                        null_mut(),
                        null(),
                    )
                };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_NOTIFY_ENUM_DIR {
                        thread::sleep(Duration::from_millis(15));
                        if handle_hud_state_reload(&shared, hwnd_bits, &mut startup_enable_pending) {
                            unsafe {
                                let _ = CloseHandle(handle);
                            }
                            return;
                        }
                        continue;
                    }
                    break;
                }
                let hit = if returned == 0 {
                    true
                } else {
                    parse_notify_filenames(&buf.0, returned as usize)
                        .iter()
                        .any(|n| n.to_ascii_lowercase() == target_fname)
                };
                if hit {
                    thread::sleep(Duration::from_millis(15));
                    if handle_hud_state_reload(&shared, hwnd_bits, &mut startup_enable_pending) {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        return;
                    }
                }
            }

            unsafe {
                let _ = CloseHandle(handle);
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn handle_hud_state_reload(
    shared: &SharedHudState,
    hwnd_bits: usize,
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
        notify_hwnd(hwnd_bits);
        return false;
    }
    let should_quit = shared
        .lock()
        .ok()
        .is_some_and(|g| g.connected && !g.snapshot.focus.hud_enabled);
    if should_quit {
        if hwnd_bits != 0 {
            unsafe {
                let _ = PostMessageW(hwnd_bits as HWND, WM_APP_QUIT, 0, 0);
            }
        }
        return true;
    }
    notify_hwnd(hwnd_bits);
    false
}

pub fn fire_ask_resolution(
    shared: SharedHudState,
    hwnd_bits: usize,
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
        let _ = http_request(
            "POST",
            "/api/cockpit/ask/resolve",
            Some(&json!({ "ask_id": ask_id, "choice": choice })),
        );
        let _ = refresh_snapshot_into(&shared);
        if let Ok(mut g) = shared.lock() {
            g.last_feedback = label.to_string();
            g.feedback_until_tick = 4;
        }
        notify_hwnd(hwnd_bits);
    });
}

pub fn fire_close_triage_selected(
    shared: SharedHudState,
    hwnd_bits: usize,
    conversation_ids: Vec<String>,
) {
    thread::spawn(move || {
        let count = conversation_ids.len();
        let res = http_request(
            "POST",
            "/api/cockpit/close_triage",
            Some(&json!({
                "op": "close_selected",
                "conversation_ids": conversation_ids,
            })),
        );
        let _ = refresh_snapshot_into(&shared);
        if let Ok(mut g) = shared.lock() {
            g.last_feedback = if res.is_ok() {
                format!("✓ Closed & archived {count} thread(s)")
            } else {
                format!("⚠ Close-triage request failed (:{} offline)", current_server_port())
            };
            g.feedback_until_tick = 4;
        }
        notify_hwnd(hwnd_bits);
    });
}

pub fn fire_set_active_chats_window(shared: SharedHudState, hwnd_bits: usize, window_mins: u64) {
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
            g.last_feedback = format!("⚠ Window update failed (:{} offline)", current_server_port());
            g.feedback_until_tick = 3;
        }
        notify_hwnd(hwnd_bits);
    });
}

pub fn fire_focus_op(shared: SharedHudState, hwnd_bits: usize, payload: serde_json::Value, feedback: &'static str) {
    thread::spawn(move || {
        let _ = http_request("POST", "/api/cockpit/focus", Some(&payload));
        let _ = refresh_snapshot_into(&shared);
        if !feedback.is_empty()
            && let Ok(mut g) = shared.lock()
        {
            g.last_feedback = feedback.to_string();
            g.feedback_until_tick = 3;
        }
        notify_hwnd(hwnd_bits);
    });
}

/// Requests a single-use 30s browser launch URL from `:4320` so the HUD can open standalone views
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

pub fn fire_config_op(shared: SharedHudState, hwnd_bits: usize, payload: serde_json::Value, feedback: &'static str) {
    thread::spawn(move || {
        let _ = http_request("POST", "/api/cockpit/config", Some(&payload));
        let _ = refresh_snapshot_into(&shared);
        if !feedback.is_empty()
            && let Ok(mut g) = shared.lock()
        {
            g.last_feedback = feedback.to_string();
            g.feedback_until_tick = 3;
        }
        notify_hwnd(hwnd_bits);
    });
}

pub fn stage_local_hud_pos(shared: &SharedHudState, x: i32, y: i32) -> u64 {
    let seq = POS_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut g) = shared.lock() {
        g.snapshot.focus.hud_pos_configured = true;
        g.snapshot.focus.hud_x = x;
        g.snapshot.focus.hud_y = y;
        g.pending_hud_pos = Some((seq, x, y));
    }
    seq
}

pub fn fire_hud_position(shared: SharedHudState, hwnd_bits: usize, seq: u64, x: i32, y: i32) {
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
        notify_hwnd(hwnd_bits);
    });
}

pub fn stage_and_fire_hud_minimized(shared: SharedHudState, hwnd_bits: usize, minimized: bool) {
    let seq = MIN_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
        notify_hwnd(hwnd_bits);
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
    hwnd_bits: usize,
    payload: serde_json::Value,
    feedback: &'static str,
) {
    if payload.get("op").and_then(|v| v.as_str()) == Some("toggle_done")
        && let Some(item_id) = payload.get("item_id").and_then(|v| v.as_str())
    {
        optimistic_toggle_todo(&shared, item_id);
        notify_hwnd(hwnd_bits);
    }
    thread::spawn(move || {
        let res = http_request("POST", "/api/cockpit/todos", Some(&payload));
        let _ = refresh_snapshot_into(&shared);
        if let Ok(mut g) = shared.lock() {
            if res.is_err() {
                g.last_feedback = format!("⚠ Todo update failed (:{} cap or offline)", current_server_port());
                g.feedback_until_tick = 3;
            } else if !feedback.is_empty() {
                g.last_feedback = feedback.to_string();
                g.feedback_until_tick = 2;
            }
        }
        notify_hwnd(hwnd_bits);
    });
}

pub fn fire_quick_todo(shared: SharedHudState, hwnd_bits: usize, text: String) {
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
        notify_hwnd(hwnd_bits);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_dto_default_uses_auto_placement() {
        let d = HudFocusDto::default();
        assert!(d.hud_enabled);
        assert!(!d.hud_pos_configured);
        assert_eq!(d.hud_x, 0);
        assert_eq!(d.hud_y, 0);
    }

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
            asks: Vec::new(),
            todos: HudTodosSnapshotDto::default(),
            token_burn: None,
            active_chats: Vec::new(),
            ..HudSnapshotDto::default()
        };
        apply_snapshot_preserving_pending_pos(&mut st, stale);
        assert!(st.connected);
        assert_eq!(st.snapshot.focus.hud_x, 120);
        assert_eq!(st.snapshot.focus.hud_y, 0);

        st.pending_hud_pos = None;
        let fresh = HudSnapshotDto {
            server_port: 4320,
            focus: HudFocusDto {
                hud_x: 0,
                hud_y: 0,
                ..HudFocusDto::default()
            },
            asks: Vec::new(),
            todos: HudTodosSnapshotDto::default(),
            token_burn: None,
            active_chats: Vec::new(),
            ..HudSnapshotDto::default()
        };
        apply_snapshot_preserving_pending_pos(&mut st, fresh);
        assert_eq!(st.snapshot.focus.hud_x, 0);
        assert_eq!(st.snapshot.focus.hud_y, 0);
    }
}
