//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/antigravity_rpc.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Pure Connect HTTP+JSON `ConversationService` client and HTTP/1.1 chunked-transfer decoder.
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

/// Decodes HTTP/1.1 `Transfer-Encoding: chunked` payloads emitted by Go's `net/http` server.
pub fn decode_http_body(headers: &str, raw_body: &[u8]) -> String {
    let is_chunked = headers.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    if !is_chunked {
        return String::from_utf8_lossy(raw_body).trim().to_string();
    }

    let mut out = Vec::with_capacity(raw_body.len());
    let mut cursor = 0usize;
    while cursor < raw_body.len() {
        let Some(rel_crlf) = raw_body[cursor..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw_body[cursor..cursor + rel_crlf]);
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        cursor += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (cursor + chunk_len).min(raw_body.len());
        out.extend_from_slice(&raw_body[cursor..end]);
        cursor = (end + 2).min(raw_body.len());
    }
    String::from_utf8_lossy(&out).trim().to_string()
}

/// Calls Antigravity's local `ConversationService/<method>` over Connect HTTP+JSON using zero external crates.
pub fn call_conversation_service(
    ls_address: &str,
    csrf_token: &str,
    method: &str,
    payload: &Value,
    timeout_ms: u64,
) -> Result<Value, String> {
    let clean_addr = ls_address
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    let clean_token = csrf_token.trim();
    if clean_addr.is_empty() || clean_token.is_empty() {
        return Err("Antigravity Language Server is not paired yet (send 1 message in any Antigravity chat to auto-pair).".to_string());
    }
    if clean_addr
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | ' ' | '\t' | '/'))
        || clean_token.chars().any(|c| matches!(c, '\r' | '\n'))
    {
        return Err("Malformed ANTIGRAVITY_LS_ADDRESS or CSRF token characters".to_string());
    }

    let mut addrs: Vec<_> = clean_addr
        .to_socket_addrs()
        .map_err(|e| format!("Invalid ANTIGRAVITY_LS_ADDRESS '{clean_addr}': {e}"))?
        .filter(|a| a.ip().is_loopback())
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "Refusing non-loopback or unresolvable ANTIGRAVITY_LS_ADDRESS '{clean_addr}'"
        ));
    }
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });

    let mut last_err = String::new();
    let mut connected_stream = None;
    for sock_addr in addrs {
        match TcpStream::connect_timeout(&sock_addr, Duration::from_millis(450)) {
            Ok(s) => {
                connected_stream = Some(s);
                break;
            }
            Err(e) => {
                last_err = format!("{sock_addr}: {e}");
            }
        }
    }
    let mut stream = connected_stream
        .ok_or_else(|| format!("Antigravity LS unreachable at {clean_addr} ({last_err})"))?;
    let rw_timeout = Some(Duration::from_millis(timeout_ms.max(400)));
    let _ = stream.set_read_timeout(rw_timeout);
    let _ = stream.set_write_timeout(rw_timeout);

    let body_bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let req_head = format!(
        "POST /product.v1.ConversationService/{method} HTTP/1.1\r\nHost: {clean_addr}\r\nContent-Type: application/json; charset=utf-8\r\nConnect-Protocol-Version: 1\r\nx-antigravity-csrf-token: {clean_token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream
        .write_all(req_head.as_bytes())
        .and_then(|()| stream.write_all(&body_bytes))
        .map_err(|e| format!("Failed sending {method} to Antigravity LS: {e}"))?;

    let mut raw = Vec::new();
    stream
        .take(2 * 1024 * 1024)
        .read_to_end(&mut raw)
        .map_err(|e| format!("Failed reading {method} response from Antigravity LS: {e}"))?;

    let Some(split_idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(format!("Malformed HTTP response from Antigravity LS ({method})"));
    };
    let headers = String::from_utf8_lossy(&raw[..split_idx]);
    let body_str = decode_http_body(&headers, &raw[split_idx + 4..]);
    let status_line = headers.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!(
            "Antigravity ConversationService/{method} returned '{status_line}': {body_str}"
        ));
    }
    serde_json::from_str::<Value>(&body_str)
        .map_err(|e| format!("Invalid JSON from ConversationService/{method}: {e}"))
}
