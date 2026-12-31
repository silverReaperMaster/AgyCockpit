//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/routes_security.rs
//!
//! 1. RESPONSIBILITY:
//!    - Loopback HTTP security guardrails for `127.0.0.1:4320`: DNS-rebinding `Host`/`Origin`/`Sec-Fetch-Site` validation, constant-time `X-Agy-Token` verification, and `HttpOnly SameSite=Strict` standalone UI cookie sessions.
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `is_allowed_host`, `is_allowed_origin`, `has_valid_ui_cookie`, `has_valid_token_header_or_query`, `extract_query_param`, `UI_SESSION_COOKIE`, `unauthorized_ui_html`, and `enforce_local_security`.
//!    - Excludes: Axum route registration and REST/SSE/MCP endpoint handlers (`routes.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Block any non-loopback `Host` header, cross-origin `Origin`, or `Sec-Fetch-Site: cross-site` request before handler execution.
//!    - Compare all bearer tokens and session cookies in constant time and rate-limit `401` audit log entries without logging secret values.
//! 4. DATA & MUTABILITY:
//!    - Stateless validation predicates plus atomic `10 s` rate-limiting counters (`LAST_LOG_SEC`, `SUPPRESSED`) for `hook.log` auth diagnostics.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and live TCP middleware + single-use ticket/cookie tests.

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::store::CockpitStore;

pub const UI_SESSION_COOKIE: &str = "agy_ui_session";

pub(crate) fn is_allowed_host(host_header: &str, port: u16) -> bool {
    let trimmed = host_header.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let port_str = port.to_string();
    let (host, req_port) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((h, after)) = rest.split_once(']') else {
            return false;
        };
        if let Some(p) = after.strip_prefix(':') {
            (h, Some(p))
        } else if after.is_empty() {
            (h, None)
        } else {
            return false;
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        (h, Some(p))
    } else {
        (trimmed.as_str(), None)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1") && req_port.is_none_or(|p| p == port_str)
}

pub(crate) fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let trimmed = origin.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return false;
    }
    if trimmed.starts_with("vscode-webview://") || trimmed.starts_with("antigravity://") {
        return true;
    }
    let Some(host_port) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let port_str = port.to_string();
    let (host, req_port) = if let Some(rest) = host_port.strip_prefix('[') {
        let Some((h, after)) = rest.split_once(']') else {
            return false;
        };
        if let Some(p) = after.strip_prefix(':') {
            (h, Some(p))
        } else if after.is_empty() {
            (h, None)
        } else {
            return false;
        }
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h, Some(p))
    } else {
        (host_port, None)
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1") && req_port.is_some_and(|p| p == port_str)
}

fn extract_query_token(query: Option<&str>) -> Option<&str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some(val) = pair.strip_prefix("token=") {
            return Some(val);
        }
    }
    None
}

fn extract_ui_cookie(headers: &HeaderMap) -> Option<&str> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(s) = val.to_str() else { continue };
        for part in s.split(';') {
            if let Some(v) = part.trim().strip_prefix("agy_ui_session=") {
                return Some(v.trim());
            }
        }
    }
    None
}

pub(crate) fn has_valid_ui_cookie(headers: &HeaderMap, store: &CockpitStore) -> bool {
    extract_ui_cookie(headers).is_some_and(|c| constant_time_eq(c, &store.ui_cookie_token))
}

pub(crate) fn has_valid_token_header_or_query(
    headers: &HeaderMap,
    query: Option<&str>,
    store: &CockpitStore,
) -> bool {
    let tok = headers
        .get("x-agy-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| extract_query_token(query));
    tok.is_some_and(|t| constant_time_eq(t, &store.auth_token))
}

pub(crate) fn extract_query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn unauthorized_ui_html(port: u16) -> Response {
    let body = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"/><title>AgyCockpit</title><style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0b0f17;color:#e2e8f0;font-family:system-ui,-apple-system,Segoe UI,sans-serif;}}div{{max-width:460px;padding:24px 28px;border-radius:12px;background:#131926;border:1px solid rgba(148,163,184,.25);line-height:1.5;}}h1{{margin:0 0 8px;font-size:18px;color:#38bdf8;}}p{{margin:0;font-size:13.5px;color:#cbd5e1;}}code{{color:#7dd3fc;}}</style></head><body><div><h1>AgyCockpit Browser Session Required</h1><p>Open <b>Attention Radar</b>, <b>Projects Switchboard</b>, <b>Todos Workspace</b>, or <b>Settings</b> from the floating Desktop HUD <code>⚙</code> menu (or right-click the HUD bar) on <code>127.0.0.1:{port}</code>. Launch tickets are single-use and expire after 30 seconds.</p></div></body></html>"
    );
    (
        StatusCode::UNAUTHORIZED,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

pub(crate) async fn enforce_local_security(
    State(store): State<CockpitStore>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(host_val) = req.headers().get(header::HOST)
        && !host_val
            .to_str()
            .is_ok_and(|s| is_allowed_host(s, store.port))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Invalid Host header (DNS rebinding guard)" })),
        )
            .into_response();
    }

    let path = req.uri().path().to_string();
    let provided_tok = req
        .headers()
        .get("x-agy-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| extract_query_token(req.uri().query()));
    let has_valid_token = provided_tok.is_some_and(|t| constant_time_eq(t, &store.auth_token));
    let has_valid_cookie = has_valid_ui_cookie(req.headers(), &store);
    let is_authed = has_valid_token || has_valid_cookie;

    let is_authed_sse = req.method() == Method::GET && path == "/api/events" && has_valid_token;
    if is_authed_sse {
        let mut resp = next.run(req).await;
        resp.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        return resp;
    }

    if let Some(val) = req.headers().get(header::ORIGIN)
        && !val.to_str().is_ok_and(|s| is_allowed_origin(s, store.port))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cross-origin request blocked" })),
        )
            .into_response();
    }
    if let Some(sfs) = req.headers().get("sec-fetch-site")
        && sfs.to_str().is_ok_and(|s| s.eq_ignore_ascii_case("cross-site"))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cross-site fetch blocked" })),
        )
            .into_response();
    }

    if req.method() != Method::OPTIONS && path == "/api/cockpit/ui_ticket" && !has_valid_token {
        log_auth_rejection(&store, req.method().as_str(), &path, provided_tok.is_some());
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Missing or invalid X-Agy-Token header" })),
        )
            .into_response();
    }

    if req.method() != Method::OPTIONS
        && path == "/mcp"
        && req.headers().contains_key(header::ORIGIN)
        && !is_authed
    {
        log_auth_rejection(&store, req.method().as_str(), &path, provided_tok.is_some());
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Missing or invalid session cookie or X-Agy-Token" })),
        )
            .into_response();
    }

    let requires_token = req.method() != Method::OPTIONS
        && (path.starts_with("/api/cockpit/")
            || path.starts_with("/api/bridge/")
            || path == "/api/events");
    if requires_token && !is_authed {
        log_auth_rejection(&store, req.method().as_str(), &path, provided_tok.is_some());
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Missing or invalid X-Agy-Token header" })),
        )
            .into_response();
    }

    next.run(req).await
}

fn log_auth_rejection(
    store: &CockpitStore,
    method: &str,
    path: &str,
    token_header_present: bool,
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static LAST_LOG_SEC: AtomicU64 = AtomicU64::new(0);
    static SUPPRESSED: AtomicU64 = AtomicU64::new(0);

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let last = LAST_LOG_SEC.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 10
        && LAST_LOG_SEC
            .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let suppressed = SUPPRESSED.swap(0, Ordering::AcqRel);
        let data_dir = store.data_dir();
        if !data_dir.as_os_str().is_empty() {
            crate::cli_ops::append_hook_log(
                &data_dir,
                &format!(
                    "server-auth 401 method={method} path={path} token_header_present={token_header_present} suppressed={suppressed}"
                ),
            );
        }
    } else {
        SUPPRESSED.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::build_router;
    use serde_json::Value;
    use std::time::Duration;

    #[test]
    fn origin_and_host_guards_block_null_origin_wrong_port_and_dns_rebinding() {
        assert!(!is_allowed_origin("null", 4320));
        assert!(!is_allowed_origin("", 4320));
        assert!(!is_allowed_origin("https://evil.example", 4320));
        assert!(!is_allowed_origin("http://127.0.0.1:3000", 4320));
        assert!(is_allowed_origin("http://127.0.0.1:4320", 4320));
        assert!(is_allowed_origin("http://localhost:4320", 4320));
        assert!(is_allowed_origin("vscode-webview://abc", 4320));
        assert!(is_allowed_origin("antigravity://app", 4320));

        assert!(!is_allowed_host("rebind.evil.tld:4320", 4320));
        assert!(!is_allowed_host("127.0.0.1:9999", 4320));
        assert!(is_allowed_host("127.0.0.1:4320", 4320));
        assert!(is_allowed_host("localhost:4320", 4320));
        assert!(is_allowed_host("[::1]:4320", 4320));
    }

    #[tokio::test]
    async fn middleware_enforces_token_on_cockpit_and_allows_health() {
        let dir = std::env::temp_dir().join(format!("agy_sec_mw_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        let token = store.auth_token.to_string();
        let app = build_router(store);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let send = |req_bytes: String| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(req_bytes.as_bytes()).await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match s.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::ConnectionReset && !buf.is_empty() =>
                    {
                        break;
                    }
                    Err(e) => panic!("read error: {e}"),
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        };

        let r_health = send(
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n".into(),
        )
        .await;
        assert!(r_health.starts_with("HTTP/1.1 200"));

        let r_evil_host = send(
            "GET /api/health HTTP/1.1\r\nHost: evil.tld:4320\r\nConnection: close\r\n\r\n".into(),
        )
        .await;
        assert!(r_evil_host.starts_with("HTTP/1.1 403"));

        let r_null_origin = send("GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: null\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_null_origin.starts_with("HTTP/1.1 403"));

        let r_no_tok = send(
            "GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n"
                .into(),
        )
        .await;
        assert!(r_no_tok.starts_with("HTTP/1.1 401"));

        let r_ok_tok = send(format!("GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nX-Agy-Token: {token}\r\nConnection: close\r\n\r\n")).await;
        assert!(r_ok_tok.starts_with("HTTP/1.1 200"));

        let r_sse_no_tok = send("GET /api/events HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: null\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_sse_no_tok.starts_with("HTTP/1.1 403"));

        let sse_hdrs = {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req = format!("GET /api/events?token={token} HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: null\r\nConnection: close\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut buf = [0u8; 2048];
            let mut acc = Vec::new();
            loop {
                let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                if n == 0 {
                    break;
                }
                acc.extend_from_slice(&buf[..n]);
                if acc.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            String::from_utf8_lossy(&acc).into_owned()
        };
        assert!(
            sse_hdrs.starts_with("HTTP/1.1 200"),
            "SSE headers: {sse_hdrs}"
        );
        assert!(
            sse_hdrs
                .to_ascii_lowercase()
                .contains("access-control-allow-origin: *"),
            "Expected ACAO: * on authed SSE, got: {sse_hdrs}"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn standalone_ui_ticket_cookie_session_and_browser_mcp_guard() {
        let dir = std::env::temp_dir().join(format!("agy_ui_ticket_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();
        let token = store.auth_token.to_string();
        let app = build_router(store);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let send = |req_bytes: String| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(req_bytes.as_bytes()).await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match s.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::ConnectionReset && !buf.is_empty() =>
                    {
                        break;
                    }
                    Err(e) => panic!("read error: {e}"),
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        };

        let r_unauth = send(
            "GET /ui/radar HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n".into(),
        )
        .await;
        assert!(r_unauth.starts_with("HTTP/1.1 401"), "got: {r_unauth}");

        let r_ticket_no_tok = send("POST /api/cockpit/ui_ticket HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nContent-Type: application/json\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"view\":\"projects\"}".into()).await;
        assert!(r_ticket_no_tok.starts_with("HTTP/1.1 401"));

        let r_ticket = send(format!(
            "POST /api/cockpit/ui_ticket HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nX-Agy-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{{\"view\":\"projects\"}}"
        )).await;
        assert!(r_ticket.starts_with("HTTP/1.1 200"), "got: {r_ticket}");
        let body = r_ticket.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed: Value = serde_json::from_str(body).unwrap();
        let launch_url = parsed["url"].as_str().unwrap();
        let launch_path = launch_url.strip_prefix("http://127.0.0.1:4320").unwrap();

        let r_launch = send(format!(
            "GET {launch_path} HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n"
        ))
        .await;
        assert!(r_launch.starts_with("HTTP/1.1 303"), "got: {r_launch}");
        assert!(
            r_launch
                .to_ascii_lowercase()
                .contains("location: /ui/projects")
        );
        let set_cookie = r_launch
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
            .expect("missing Set-Cookie header");
        assert!(
            set_cookie.contains("HttpOnly")
                && set_cookie.contains("SameSite=Strict")
                && set_cookie.contains("Path=/")
        );
        let cookie_pair = set_cookie
            .split_once(':')
            .unwrap()
            .1
            .trim()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let r_replay = send(format!(
            "GET {launch_path} HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n"
        ))
        .await;
        assert!(
            r_replay.starts_with("HTTP/1.1 401"),
            "ticket replay must fail, got: {r_replay}"
        );

        let r_proj = send(format!(
            "GET /ui/projects HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n"
        )).await;
        assert!(r_proj.starts_with("HTTP/1.1 200"));
        assert!(
            !r_proj.contains(&token),
            "standalone HTML must not leak auth.token"
        );

        let rpc_body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let r_mcp_no_cookie = send(format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: http://127.0.0.1:4320\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rpc_body}",
            rpc_body.len()
        )).await;
        assert!(
            r_mcp_no_cookie.starts_with("HTTP/1.1 401"),
            "browser /mcp without cookie must be 401"
        );

        let r_mcp_cookie = send(format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: http://127.0.0.1:4320\r\nCookie: {cookie_pair}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rpc_body}",
            rpc_body.len()
        )).await;
        assert!(
            r_mcp_cookie.starts_with("HTTP/1.1 200"),
            "browser /mcp with cookie must be 200"
        );

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
