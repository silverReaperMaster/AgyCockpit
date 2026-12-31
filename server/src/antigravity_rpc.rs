//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/antigravity_rpc.rs
//!
//! 1. RESPONSIBILITY:
//!    - Pure zero-crate Connect HTTP+JSON `ConversationService` loopback client, IPv4-first `localhost:<port>` dialer, and HTTP/1.1 chunked-transfer decoder.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `decode_http_body`, `resolve_loopback_addrs`, and `call_conversation_service`.
//!    - Excludes: Session pairing storage (`store.rs`) and higher-level conversation pagination/hygiene (`agy_radar_parse.rs`, `agy_hygiene.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Enforce strict loopback-only destination filtering (`ip().is_loopback()`) and `2 MiB` bounded reads (`.take(2 * 1024 * 1024)`).
//!    - Always synthesize and dial IPv4 `127.0.0.1:<port>` first for `localhost:<port>` so IPv4-only Antigravity LS listeners never fail with `[::1]:<port>: connection timed out`.
//!    - Never log, persist, or echo `csrf_token` values in error strings or responses.
//! 4. DATA & MUTABILITY:
//!    - Stateless synchronous TCP loopback RPC helper; allocates only bounded request/response buffers on each call.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `localhost:<port>` -> `127.0.0.1` listener unit tests.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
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

/// Resolves a loopback `host:port` string into unique loopback `SocketAddr`s ordered IPv4-first.
/// Explicitly synthesizes `127.0.0.1:<port>` at index `0` whenever host is `localhost` so IPv4-only
/// Antigravity LS processes are always reached first even if OS name resolution prefers or returns only `::1`.
pub fn resolve_loopback_addrs(clean_addr: &str) -> Result<Vec<SocketAddr>, String> {
    let mut addrs: Vec<SocketAddr> = Vec::new();
    if let Some((host, port_str)) = clean_addr.rsplit_once(':')
        && host.eq_ignore_ascii_case("localhost")
    {
        let port = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .ok_or_else(|| {
                format!("Invalid localhost port in ANTIGRAVITY_LS_ADDRESS '{clean_addr}'")
            })?;
        addrs.push(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        if let Ok(resolved) = clean_addr.to_socket_addrs() {
            for a in resolved.filter(|a| a.ip().is_loopback()) {
                if !addrs.contains(&a) {
                    addrs.push(a);
                }
            }
        }
        addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
        return Ok(addrs);
    }

    let resolved = clean_addr
        .to_socket_addrs()
        .map_err(|e| format!("Invalid ANTIGRAVITY_LS_ADDRESS '{clean_addr}': {e}"))?;
    for a in resolved.filter(|a| a.ip().is_loopback()) {
        if !addrs.contains(&a) {
            addrs.push(a);
        }
    }
    if addrs.is_empty() {
        return Err(format!(
            "Refusing non-loopback or unresolvable ANTIGRAVITY_LS_ADDRESS '{clean_addr}'"
        ));
    }
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
    Ok(addrs)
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
        return Err("Local ConversationService session is not connected yet (send 1 message in any Antigravity chat).".to_string());
    }
    if clean_addr
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | ' ' | '\t' | '/'))
        || clean_token.chars().any(|c| matches!(c, '\r' | '\n'))
    {
        return Err("Malformed ANTIGRAVITY_LS_ADDRESS or CSRF token characters".to_string());
    }

    let addrs = resolve_loopback_addrs(clean_addr)?;
    let dial_timeout = Duration::from_millis(timeout_ms.clamp(150, 350));
    let mut attempt_errors = Vec::with_capacity(addrs.len());
    let mut connected_stream = None;
    for sock_addr in addrs {
        match TcpStream::connect_timeout(&sock_addr, dial_timeout) {
            Ok(s) => {
                connected_stream = Some(s);
                break;
            }
            Err(e) => {
                attempt_errors.push(format!("{sock_addr}: {e}"));
            }
        }
    }
    let mut stream = connected_stream.ok_or_else(|| {
        format!(
            "Antigravity LS unreachable at {clean_addr} ({})",
            attempt_errors.join("; ")
        )
    })?;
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
        return Err(format!(
            "Malformed HTTP response from Antigravity LS ({method})"
        ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;

    #[test]
    fn localhost_loopback_resolution_puts_ipv4_first_and_connects_to_ipv4_only_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ipv4 loopback");
        let port = listener.local_addr().expect("local addr").port();

        let addrs = resolve_loopback_addrs(&format!("localhost:{port}")).unwrap();
        assert!(!addrs.is_empty());
        assert_eq!(addrs[0], SocketAddr::from(([127, 0, 0, 1], port)));

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept ipv4 connection");
            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 1024];
            let mut expected_total: Option<usize> = None;
            loop {
                let n = stream.read(&mut chunk).expect("read request");
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&chunk[..n]);
                if expected_total.is_none()
                    && let Some(hdr_end) = req_buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hdrs = String::from_utf8_lossy(&req_buf[..hdr_end]);
                    let content_len = hdrs
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    expected_total = Some(hdr_end + 4 + content_len);
                }
                if let Some(total) = expected_total
                    && req_buf.len() >= total
                {
                    break;
                }
            }
            let req_txt = String::from_utf8_lossy(&req_buf);
            assert!(req_txt.starts_with("POST /product.v1.ConversationService/ListConversations HTTP/1.1"));
            assert!(req_txt.to_ascii_lowercase().contains("x-antigravity-csrf-token: ephemeral-nonce-1"));
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"conversations\":[{\"id\":\"conv-ipv4\"}]}",
                )
                .expect("write response");
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });

        let res = call_conversation_service(
            &format!("http://localhost:{port}/"),
            "ephemeral-nonce-1",
            "ListConversations",
            &json!({ "pageSize": 1 }),
            1000,
        )
        .expect("localhost dial to IPv4-only listener must succeed");
        handle.join().expect("server thread");

        assert_eq!(res["conversations"][0]["id"], "conv-ipv4");
    }

    #[test]
    fn rejects_non_loopback_and_decodes_chunked_bodies() {
        assert!(resolve_loopback_addrs("8.8.8.8:443").is_err());
        let chunked = b"7\r\n{\"ok\":t\r\n4\r\nrue}\r\n0\r\n\r\n";
        let decoded = decode_http_body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n", chunked);
        assert_eq!(decoded, "{\"ok\":true}");
    }
}
