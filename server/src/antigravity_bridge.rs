//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/antigravity_bridge.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Standalone Antigravity IDE bridge: LS pairing enrichment, SessionStart/PostToolUse/Stop run-state telemetry, zero-idle GetConversation poller, CreateConversation launcher, Q&A 1-chat-floor anchor spawner, and canonical SHA-256 project color spine.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Do:        Poll ConversationService/GetConversation only while at least one tracked session is Running so idle CPU and network overhead stay zero.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agy_cockpit::now_ms;
use crate::antigravity_rpc::call_conversation_service;
use crate::store::CockpitStore;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeRunStatus {
    #[default]
    Running,
    ReadyToAudit,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSession {
    pub conversation_id: String,
    pub agy_project_id: String,
    pub workspace_path: String,
    pub target_path: String,
    pub title: String,
    pub model: String,
    pub status: BridgeRunStatus,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeStatus {
    pub paired: bool,
    pub reachable: bool,
    pub ls_address: String,
    pub paired_projects: usize,
    pub last_paired_ms: u64,
    pub sessions: Vec<BridgeSession>,
}

/// Superset hook/pairing payload accepted by both `POST /api/cockpit/pair` and `POST /api/bridge/hook`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeHookRequest {
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub edited_path: String,
    #[serde(default)]
    pub ls_address: String,
    #[serde(default)]
    pub csrf_token: String,
    #[serde(default)]
    pub agy_project_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeLaunchRequest {
    #[serde(default)]
    pub agy_project_id: String,
    #[serde(default)]
    pub workspace_path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub target_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeLaunchResponse {
    pub conversation_id: String,
    pub conversation_uri: String,
    pub title: String,
    pub agy_project_id: String,
    pub session: BridgeSession,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeDismissRequest {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub target_path: String,
    #[serde(default)]
    pub all: bool,
}

#[derive(Default)]
struct BridgeHubInner {
    sessions: HashMap<String, BridgeSession>,
}

#[derive(Clone, Default)]
pub struct BridgeHub {
    inner: Arc<Mutex<BridgeHubInner>>,
}

impl BridgeHub {
    pub fn new() -> Self {
        Self::default()
    }
}

fn session_key(conv_id: &str, target_path: &str) -> String {
    if target_path.trim().is_empty() {
        format!("conv::{conv_id}")
    } else {
        format!("{conv_id}::{}", target_path.trim().replace('\\', "/").to_ascii_lowercase())
    }
}

fn cap_sessions(sessions: &mut HashMap<String, BridgeSession>) {
    const MAX_SESSIONS: usize = 200;
    while sessions.len() > MAX_SESSIONS {
        let evict = sessions
            .iter()
            .filter(|(_, s)| s.status != BridgeRunStatus::Running)
            .min_by_key(|(_, s)| s.updated_at_ms)
            .or_else(|| sessions.iter().min_by_key(|(_, s)| s.updated_at_ms))
            .map(|(k, _)| k.clone());
        if let Some(k) = evict {
            sessions.remove(&k);
        } else {
            break;
        }
    }
}

/// Pure zero-crate SHA-256 returning the full 8-word big-endian state.
fn sha256_words(data: &[u8]) -> [u32; 8] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h
}

fn sha256_first_u32(data: &[u8]) -> u32 {
    sha256_words(data)[0]
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let words = sha256_words(data);
    let mut out = String::with_capacity(64);
    for w in words {
        use std::fmt::Write;
        let _ = write!(&mut out, "{w:08x}");
    }
    out
}

/// Canonical deterministic SHA-256 7-circle project color spine.
/// Returns `(default_label, color_icon, spine_hex)`. Custom labels/colors belong in `~/.agy-cockpit/cockpit.db` (`cockpit_projects`).
pub fn resolve_default_project_spine(project_id: &str) -> (&'static str, &'static str, &'static str) {
    let pid = project_id.trim();
    match pid {
        "" | "outside-of-project" => ("Scratch", "\u{1F7E1}", "#eab308"),
        other => {
            const PALETTE: [(&str, &str); 7] = [
                ("\u{1F534}", "#ef4444"),
                ("\u{1F7E0}", "#f97316"),
                ("\u{1F7E1}", "#eab308"),
                ("\u{1F7E2}", "#22c55e"),
                ("\u{1F535}", "#38bdf8"),
                ("\u{1F7E3}", "#a855f7"),
                ("\u{1F7E4}", "#d97706"),
            ];
            let idx = (sha256_first_u32(other.as_bytes()) as usize) % PALETTE.len();
            let (icon, hex) = PALETTE[idx];
            ("", icon, hex)
        }
    }
}

impl CockpitStore {
    /// Unified Antigravity lifecycle hook receiver (`SessionStart`, `PostToolUse`, `Stop`) + LS pairing enrichment.
    pub fn handle_bridge_hook(&self, req: BridgeHookRequest) -> Result<Value, String> {
        let addr = req
            .ls_address
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_string();
        let tok = req.csrf_token.trim().to_string();
        let conv_id = req.conversation_id.trim().to_string();
        let mut agy_pid = req.agy_project_id.trim().to_string();

        // Enrich missing agy_project_id from live ConversationService when credentials + conversation_id exist.
        if agy_pid.is_empty()
            && !conv_id.is_empty()
            && !addr.is_empty()
            && !tok.is_empty()
            && let Ok(conv) = call_conversation_service(
                &addr,
                &tok,
                "GetConversation",
                &json!({ "conversationId": conv_id }),
                700,
            )
            && let Some(pid) = conv
                .pointer("/metadata/projectId")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        {
            agy_pid = pid.trim().to_string();
        }

        let ts = now_ms();
        if !addr.is_empty() && !tok.is_empty() {
            let slot = if agy_pid.is_empty() { "__default__" } else { &agy_pid };
            let conn = self.open_local_conn()?;
            conn.execute(
                "INSERT INTO ls_pairings (slot_key, ls_address, csrf_token, agy_project_id, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(slot_key) DO UPDATE SET
                   ls_address = excluded.ls_address,
                   csrf_token = excluded.csrf_token,
                   agy_project_id = excluded.agy_project_id,
                   updated_at_ms = excluded.updated_at_ms",
                params![slot, addr, tok, agy_pid, ts as i64],
            )
            .map_err(|e| e.to_string())?;
        }

        let ws_path = req
            .workspace_paths
            .first()
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| req.cwd.trim().to_string());
        let ev = req.event.trim();

        if ev == "PostToolUse" && !conv_id.is_empty() {
            let edited = req.edited_path.trim().replace('\\', "/");
            if !edited.is_empty() {
                let key = session_key(&conv_id, &edited);
                let base = edited.rsplit('/').next().unwrap_or(&edited);
                let (_, icon, _) = resolve_default_project_spine(&agy_pid);
                if let Ok(mut guard) = self.bridge.inner.lock() {
                    let entry = guard.sessions.entry(key).or_insert_with(|| BridgeSession {
                        conversation_id: conv_id.clone(),
                        agy_project_id: agy_pid.clone(),
                        workspace_path: ws_path.clone(),
                        target_path: edited.clone(),
                        title: format!("{icon} \u{26A1}[WORK] {base}"),
                        model: "inherit".to_string(),
                        status: BridgeRunStatus::Running,
                        started_at_ms: ts,
                        updated_at_ms: ts,
                    });
                    entry.status = BridgeRunStatus::Running;
                    entry.updated_at_ms = ts;
                    if !agy_pid.is_empty() {
                        entry.agy_project_id = agy_pid.clone();
                    }
                    cap_sessions(&mut guard.sessions);
                }
                self.emit("bridge_sessions_updated", &agy_pid, &edited);
            }
        } else if ev == "Stop" && !conv_id.is_empty() {
            let mut changed = false;
            if let Ok(mut guard) = self.bridge.inner.lock() {
                for sess in guard.sessions.values_mut() {
                    if sess.conversation_id == conv_id && sess.status == BridgeRunStatus::Running {
                        sess.status = BridgeRunStatus::ReadyToAudit;
                        sess.updated_at_ms = ts;
                        changed = true;
                    }
                }
            }
            if changed {
                self.emit("bridge_sessions_updated", &agy_pid, "stop");
            }
            self.emit("cockpit_updated", &agy_pid, &conv_id);
        } else if ev == "PreInvocation" && !conv_id.is_empty() {
            let st = self.clone();
            let cid = conv_id.clone();
            std::thread::spawn(move || {
                let _ = st.clear_wait_status_if_present(&cid);
            });
            self.emit("cockpit_updated", &agy_pid, &conv_id);
        } else if ev == "SessionStart" {
            self.emit("cockpit_updated", &agy_pid, &conv_id);
        }

        Ok(json!({
            "ok": true,
            "agy_project_id": agy_pid,
            "event": ev,
        }))
    }

    /// Public Antigravity bridge status (`GET /api/bridge/status`); never leaks CSRF tokens.
    pub fn get_bridge_status(
        &self,
        probe_reachability: bool,
        project_filter: Option<&str>,
    ) -> Result<BridgeStatus, String> {
        let conn = self.open_local_read_conn()?;
        let paired_projects: usize = conn
            .query_row(
                "SELECT COUNT(*) FROM ls_pairings WHERE ls_address != '' AND csrf_token != ''",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        let mut stmt = conn
            .prepare(
                "SELECT ls_address, csrf_token, updated_at_ms
                 FROM ls_pairings
                 WHERE ls_address != '' AND csrf_token != ''
                 ORDER BY updated_at_ms DESC LIMIT 5",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(String, String, u64)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            })
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();

        let (paired, reachable, ls_address, last_paired_ms) = if rows.is_empty() {
            (false, false, String::new(), 0)
        } else if probe_reachability {
            let mut found = None;
            for (addr, tok, ts) in &rows {
                if call_conversation_service(
                    addr,
                    tok,
                    "ListConversations",
                    &json!({ "pageSize": 1 }),
                    450,
                )
                .is_ok()
                {
                    found = Some((addr.clone(), *ts));
                    break;
                }
            }
            if let Some((addr, ts)) = found {
                (true, true, addr, ts)
            } else {
                let (addr, _, ts) = &rows[0];
                (true, false, addr.clone(), *ts)
            }
        } else {
            let (addr, _, ts) = &rows[0];
            (true, true, addr.clone(), *ts)
        };

        let filter_norm = project_filter.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let mut sessions: Vec<BridgeSession> = self
            .bridge
            .inner
            .lock()
            .map_err(|e| e.to_string())?
            .sessions
            .values()
            .filter(|s| {
                filter_norm.as_ref().is_none_or(|f| {
                    s.agy_project_id.to_ascii_lowercase() == *f
                        || s.workspace_path.to_ascii_lowercase().contains(f)
                })
            })
            .cloned()
            .collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));

        Ok(BridgeStatus {
            paired,
            reachable,
            ls_address,
            paired_projects,
            last_paired_ms,
            sessions,
        })
    }

    /// Launches a new Antigravity conversation (`POST /api/bridge/launch`) via `ConversationService/CreateConversation`.
    pub fn launch_bridge_conversation(
        &self,
        req: BridgeLaunchRequest,
    ) -> Result<BridgeLaunchResponse, String> {
        let (ls_addr, csrf) = self
            .resolve_ls_creds()
            .ok_or_else(|| "Antigravity Language Server is not paired yet".to_string())?;
        let pid = req.agy_project_id.trim().to_string();
        let (_, default_icon, _) = resolve_default_project_spine(&pid);
        let title = if req.title.trim().is_empty() {
            format!("{default_icon} \u{26A1}[WORK] New Session")
        } else {
            req.title.trim().to_string()
        };
        let tags = if req.tags.is_empty() {
            vec!["status:work".to_string()]
        } else {
            req.tags.clone()
        };
        let mut body = json!({
            "title": title,
            "tags": tags,
        });
        if let Some(obj) = body.as_object_mut() {
            if !pid.is_empty() && pid != "outside-of-project" {
                obj.insert("projectId".to_string(), json!(pid));
            }
            let model = req.model.trim();
            if !model.is_empty() && model != "inherit" {
                obj.insert("model".to_string(), json!(model));
            }
            if !req.prompt.trim().is_empty() {
                obj.insert("prompt".to_string(), json!([{ "text": req.prompt.trim() }]));
            }
        }

        let resp = call_conversation_service(&ls_addr, &csrf, "CreateConversation", &body, 4000)?;
        let conv_id = resp
            .pointer("/conversation/id")
            .or_else(|| resp.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("CreateConversation returned no conversation.id: {resp}"))?
            .to_string();

        let ts = now_ms();
        let has_prompt = !req.prompt.trim().is_empty();
        let session = BridgeSession {
            conversation_id: conv_id.clone(),
            agy_project_id: pid.clone(),
            workspace_path: req.workspace_path.trim().to_string(),
            target_path: req.target_path.trim().to_string(),
            title: title.clone(),
            model: if req.model.trim().is_empty() {
                "inherit".to_string()
            } else {
                req.model.trim().to_string()
            },
            status: if has_prompt {
                BridgeRunStatus::Running
            } else {
                BridgeRunStatus::ReadyToAudit
            },
            started_at_ms: ts,
            updated_at_ms: ts,
        };

        if has_prompt {
            let mut guard = self.bridge.inner.lock().map_err(|e| e.to_string())?;
            guard
                .sessions
                .insert(session_key(&conv_id, &session.target_path), session.clone());
            cap_sessions(&mut guard.sessions);
        }
        self.emit("bridge_sessions_updated", &pid, &conv_id);
        self.emit("cockpit_updated", &pid, &conv_id);

        Ok(BridgeLaunchResponse {
            conversation_uri: format!("conversation://{conv_id}"),
            conversation_id: conv_id,
            title,
            agy_project_id: pid,
            session,
        })
    }

    /// Spawns a zero-token empty `<ProjColor> 💬[CHAT] <Project> Q&A` 1-chat-floor anchor (`tags: ["status:chat", "keep"]`).
    pub(crate) fn spawn_empty_qa_anchor(
        &self,
        ls_addr: &str,
        csrf: &str,
        pid: &str,
        proj_name: &str,
        proj_icon: &str,
    ) -> Result<String, String> {
        let clean_name = if proj_name.trim().is_empty() {
            "Project"
        } else {
            proj_name.trim()
        };
        let title = format!("{proj_icon} \u{1F4AC}[CHAT] {clean_name} Q&A");
        let mut body = json!({
            "title": title,
            "tags": ["status:chat", "keep"],
        });
        if !pid.trim().is_empty()
            && pid != "outside-of-project"
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("projectId".to_string(), json!(pid));
        }
        let resp = call_conversation_service(ls_addr, csrf, "CreateConversation", &body, 2500)?;
        let conv_id = resp
            .pointer("/conversation/id")
            .or_else(|| resp.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("CreateConversation Q&A anchor returned no id: {resp}"))?
            .to_string();
        Ok(conv_id)
    }

    /// Clears `ready_to_audit` session badges (`POST /api/bridge/dismiss`).
    pub fn dismiss_bridge_sessions(
        &self,
        req: BridgeDismissRequest,
    ) -> Result<BridgeStatus, String> {
        let clean_cid = req.conversation_id.trim();
        let clean_path = req.target_path.trim().replace('\\', "/").to_ascii_lowercase();
        {
            let mut guard = self.bridge.inner.lock().map_err(|e| e.to_string())?;
            guard.sessions.retain(|_, s| {
                if req.all {
                    return s.status == BridgeRunStatus::Running;
                }
                if !clean_cid.is_empty() && s.conversation_id == clean_cid {
                    return false;
                }
                if !clean_path.is_empty()
                    && s.target_path.replace('\\', "/").to_ascii_lowercase() == clean_path
                {
                    return false;
                }
                true
            });
        }
        self.emit("bridge_sessions_updated", "", "dismiss");
        self.get_bridge_status(false, None)
    }

    /// Zero-idle-cost single polling pass: only calls `GetConversation` if >= 1 tracked session is `Running`.
    pub fn poll_running_bridge_sessions_once(&self) {
        let running: Vec<(String, String)> = {
            let Ok(guard) = self.bridge.inner.lock() else {
                return;
            };
            let mut seen = Vec::new();
            for s in guard.sessions.values() {
                if s.status == BridgeRunStatus::Running
                    && !seen.iter().any(|(_, c)| c == &s.conversation_id)
                {
                    seen.push((s.agy_project_id.clone(), s.conversation_id.clone()));
                }
            }
            seen
        };
        if running.is_empty() {
            return;
        }
        let Some((ls_addr, csrf)) = self.resolve_ls_creds() else {
            return;
        };

        for (pid, conv_id) in running {
            let Ok(conv_json) = call_conversation_service(
                &ls_addr,
                &csrf,
                "GetConversation",
                &json!({ "conversationId": conv_id }),
                900,
            ) else {
                continue;
            };
            let run_state = conv_json
                .pointer("/state/runState")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !run_state.is_empty() && run_state != "RUN_STATE_RUNNING" {
                let ts = now_ms();
                let mut flipped = false;
                if let Ok(mut guard) = self.bridge.inner.lock() {
                    for sess in guard.sessions.values_mut() {
                        if sess.conversation_id == conv_id && sess.status == BridgeRunStatus::Running {
                            sess.status = BridgeRunStatus::ReadyToAudit;
                            sess.updated_at_ms = ts;
                            flipped = true;
                        }
                    }
                }
                if flipped {
                    self.emit("bridge_sessions_updated", &pid, &conv_id);
                    self.emit("cockpit_updated", &pid, &conv_id);
                }
            }
        }
    }
}

/// Spawns a zero-idle-cost background Tokio poller checking `ConversationService/GetConversation` only while sessions are `Running`.
pub fn spawn_bridge_session_poller(store: CockpitStore) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(1800));
        loop {
            interval.tick().await;
            let st = store.clone();
            let _ = tokio::task::spawn_blocking(move || st.poll_running_bridge_sessions_once()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_project_spine_uses_scratch_and_sha256_palette() {
        assert_eq!(
            resolve_default_project_spine("outside-of-project"),
            ("Scratch", "\u{1F7E1}", "#eab308")
        );
        assert_eq!(
            resolve_default_project_spine(""),
            ("Scratch", "\u{1F7E1}", "#eab308")
        );
        // Any UUID gets a deterministic circle + hex (never empty or gray square)
        let (lbl1, icon1, hex1) = resolve_default_project_spine("11111111-2222-3333-4444-555555555555");
        let (_, icon2, hex2) = resolve_default_project_spine("11111111-2222-3333-4444-555555555555");
        assert_eq!(lbl1, "");
        assert_eq!(icon1, icon2);
        assert_eq!(hex1, hex2);
        assert!(hex1.starts_with('#'));
        assert_ne!(icon1, "▫️");
    }

    #[test]
    fn bridge_hook_tracks_post_tool_use_and_flips_on_stop() {
        let dir = std::env::temp_dir().join(format!("agy_bridge_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        store
            .handle_bridge_hook(BridgeHookRequest {
                event: "PostToolUse".into(),
                conversation_id: "conv-123".into(),
                workspace_paths: vec!["/workspace/demo".into()],
                cwd: "/workspace/demo".into(),
                edited_path: "/workspace/demo/server/src/main.rs".into(),
                ls_address: "127.0.0.1:59998".into(),
                csrf_token: "secret-tok".into(),
                agy_project_id: "11111111-2222-3333-4444-555555555555".into(),
            })
            .unwrap();

        let st1 = store.get_bridge_status(false, None).unwrap();
        assert!(st1.paired);
        assert_eq!(st1.sessions.len(), 1);
        assert_eq!(st1.sessions[0].status, BridgeRunStatus::Running);

        store
            .handle_bridge_hook(BridgeHookRequest {
                event: "Stop".into(),
                conversation_id: "conv-123".into(),
                agy_project_id: "11111111-2222-3333-4444-555555555555".into(),
                ..Default::default()
            })
            .unwrap();

        let st2 = store.get_bridge_status(false, None).unwrap();
        assert_eq!(st2.sessions[0].status, BridgeRunStatus::ReadyToAudit);

        let st3 = store
            .dismiss_bridge_sessions(BridgeDismissRequest {
                conversation_id: "conv-123".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(st3.sessions.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
