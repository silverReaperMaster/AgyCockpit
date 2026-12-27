//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/routes.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Axum HTTP REST, Server-Sent Events (`/api/events`), and Streamable HTTP MCP (`/mcp`) router for `agy-cockpit-server` (`:4320`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Keep ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN strictly in ~/.agy-cockpit/cockpit.db and process RAM; never return raw CSRF tokens in HTTP/MCP responses.
//!    - Never:     Never commit local pairing tokens or cockpit.db state into Git.

use std::convert::Infallible;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

use crate::agy_catalog::CockpitFullSnapshot;
use crate::agy_cockpit::{
    AskArchitectCard, AskArchitectOutcome, AskArchitectRequest, AskResolveRequest,
    CockpitFocusOpRequest, CockpitFocusState, CockpitSeedRequest, ask_architect_async,
};
use crate::agy_hygiene::{CloseTriageActionRequest, ProjectLifecycleRequest, ThreadMutationRequest};
use crate::agy_todos::TodosMutateRequest;
use crate::agy_token_burn::TokenBurnSnapshot;
use crate::antigravity_bridge::{
    BridgeDismissRequest, BridgeHookRequest, BridgeLaunchRequest, BridgeLaunchResponse,
    BridgeStatus,
};
use crate::mcp_server;
use crate::store::{CockpitStore, HudSlimSnapshot};

pub type ApiError = (StatusCode, Json<Value>);
pub type ApiResult<T> = Result<Json<T>, ApiError>;

pub fn map_store_err(msg: String) -> ApiError {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

async fn run_blocking<T, F>(f: F) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(val)) => Ok(Json(val)),
        Ok(Err(e)) => Err(map_store_err(e)),
        Err(join_err) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Worker panic: {join_err}") })),
        )),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct CockpitSearchQuery {
    pub q: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TokenBurnQuery {
    pub refresh: Option<u8>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CarbonCapRequest {
    pub cap: usize,
}

#[derive(Debug, Default, Deserialize)]
pub struct ActiveWindowRequest {
    pub window_mins: u64,
}

#[derive(Debug, Default, Deserialize)]
pub struct BridgeStatusQuery {
    #[serde(default)]
    pub probe: bool,
    pub project: Option<String>,
}

fn is_allowed_host(host_header: &str, port: u16) -> bool {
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
    matches!(host, "127.0.0.1" | "localhost" | "::1")
        && req_port.is_none_or(|p| p == port_str)
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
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
    matches!(host, "127.0.0.1" | "localhost" | "::1")
        && req_port.is_some_and(|p| p == port_str)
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

const UI_SESSION_COOKIE: &str = "agy_ui_session";

fn extract_ui_cookie(headers: &axum::http::HeaderMap) -> Option<&str> {
    for val in headers.get_all(header::COOKIE).iter() {
        let Ok(s) = val.to_str() else { continue };
        for part in s.split(';') {
            if let Some(v) = part.trim().strip_prefix("agy_ui_session=") {
                return Some(v.trim());
            }
        }
    }
    None
}

fn has_valid_ui_cookie(headers: &axum::http::HeaderMap, store: &CockpitStore) -> bool {
    extract_ui_cookie(headers)
        .is_some_and(|c| constant_time_eq(c, &store.ui_cookie_token))
}

fn has_valid_token_header_or_query(headers: &axum::http::HeaderMap, query: Option<&str>, store: &CockpitStore) -> bool {
    let tok = headers
        .get("x-agy-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .or_else(|| extract_query_token(query));
    tok.is_some_and(|t| constant_time_eq(t, &store.auth_token))
}

fn extract_query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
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

async fn enforce_local_security(
    State(store): State<CockpitStore>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(host_val) = req.headers().get(header::HOST)
        && !host_val.to_str().is_ok_and(|s| is_allowed_host(s, store.port))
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
    let has_valid_token =
        provided_tok.is_some_and(|t| constant_time_eq(t, &store.auth_token));
    let has_valid_cookie = has_valid_ui_cookie(req.headers(), &store);
    let is_authed = has_valid_token || has_valid_cookie;

    // SEP-1865 sandboxed MCP App iframes execute with an opaque `Origin: null`.
    // Permit `GET /api/events` ONLY when presenting the matching per-install `auth.token`.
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

    // Only local processes holding `auth.token` may mint standalone browser launch tickets.
    if req.method() != Method::OPTIONS && path == "/api/cockpit/ui_ticket" && !has_valid_token {
        log_auth_rejection(&store, req.method().as_str(), &path, provided_tok.is_some());
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Missing or invalid X-Agy-Token header" })),
        )
            .into_response();
    }

    // Browser `fetch('/mcp')` sends an `Origin` header and must hold a valid token or session cookie.
    // Non-browser MCP clients (no `Origin` header) remain exempt.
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

    // Require local `auth.token` OR valid `SameSite=Strict` UI session cookie on `/api/cockpit/*`,
    // `/api/bridge/*`, and `/api/events`. `GET /api/health` and non-browser `/mcp` remain exempt.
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

fn log_auth_rejection(store: &CockpitStore, method: &str, path: &str, token_header_present: bool) {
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

pub fn build_router(store: CockpitStore) -> Router {
    let allowed_port = store.port;
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .is_ok_and(|s| is_allowed_origin(s, allowed_port))
        }))
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers(Any);

    Router::new()
        .route("/", get(get_ui_root))
        .route("/ui", get(get_ui_root))
        .route("/ui/launch", get(get_ui_launch))
        .route("/ui/radar", get(get_ui_radar))
        .route("/ui/projects", get(get_ui_projects))
        .route("/ui/todos", get(get_ui_todos))
        .route("/favicon.ico", get(get_favicon))
        .route("/api/health", get(get_health))
        .route("/api/events", get(sse_events))
        .route("/api/cockpit/ui_ticket", post(post_cockpit_ui_ticket))
        .route("/api/cockpit/pair", post(post_cockpit_pair))
        .route("/api/bridge/hook", post(post_cockpit_pair))
        .route("/api/bridge/status", get(get_bridge_status))
        .route("/api/bridge/launch", post(post_bridge_launch))
        .route("/api/bridge/dismiss", post(post_bridge_dismiss))
        .route("/api/cockpit/snapshot", get(get_cockpit_snapshot))
        .route("/api/cockpit/hud", get(get_hud_slim_snapshot))
        .route("/api/cockpit/token_burn", get(get_cockpit_token_burn))
        .route("/api/cockpit/token_burn/cap", post(post_cockpit_carbon_cap))
        .route("/api/cockpit/token_burn/window", post(post_cockpit_active_window))
        .route("/api/cockpit/config", post(post_cockpit_config))
        .route("/api/cockpit/ask", post(post_cockpit_ask))
        .route("/api/cockpit/ask/resolve", post(post_cockpit_ask_resolve))
        .route("/api/cockpit/todos", post(post_cockpit_todos))
        .route("/api/cockpit/focus", post(post_cockpit_focus))
        .route("/api/cockpit/thread", post(post_cockpit_thread))
        .route("/api/cockpit/sweep", post(post_cockpit_sweep))
        .route("/api/cockpit/close_triage", post(post_cockpit_close_triage))
        .route("/api/cockpit/projects/state", post(post_cockpit_project_state))
        .route("/mcp", post(post_mcp).get(get_mcp).delete(delete_mcp))
        .layer(cors)
        .layer(middleware::from_fn_with_state(store.clone(), enforce_local_security))
        .with_state(store)
}

async fn get_health(State(store): State<CockpitStore>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "agy-cockpit-server",
        "port": store.port,
        "boot_id": &*store.boot_id,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Debug, Default, Deserialize)]
struct UiTicketRequest {
    #[serde(default)]
    view: Option<String>,
}

fn normalize_ui_view(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim).unwrap_or("radar") {
        "projects" => "projects",
        "todos" => "todos",
        "settings" => "settings",
        _ => "radar",
    }
}

fn unauthorized_ui_html(port: u16) -> Response {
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

async fn get_ui_root() -> Response {
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, "/ui/radar")],
    )
        .into_response()
}

async fn get_favicon() -> Response {
    const FAVICON: &[u8] = include_bytes!("../../assets/favicon.ico");
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/x-icon"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FAVICON,
    )
        .into_response()
}

async fn post_cockpit_ui_ticket(
    State(store): State<CockpitStore>,
    Json(req): Json<UiTicketRequest>,
) -> Json<Value> {
    let view = normalize_ui_view(req.view.as_deref());
    let ticket = store.issue_ui_ticket();
    Json(json!({
        "url": format!("http://127.0.0.1:{}/ui/launch?ticket={ticket}&view={view}", store.port)
    }))
}

async fn get_ui_launch(State(store): State<CockpitStore>, req: Request) -> Response {
    let query = req.uri().query();
    let ticket = extract_query_param(query, "ticket").unwrap_or("");
    let view = normalize_ui_view(extract_query_param(query, "view"));
    if !store.consume_ui_ticket(ticket) {
        return unauthorized_ui_html(store.port);
    }
    let location = match view {
        "projects" => "/ui/projects",
        "todos" => "/ui/todos",
        "settings" => "/ui/radar?settings=1",
        _ => "/ui/radar",
    };
    let cookie = format!(
        "{UI_SESSION_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/",
        store.ui_cookie_token
    );
    let mut resp = (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, location),
            (header::CACHE_CONTROL, "no-store"),
        ],
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

fn serve_standalone_ui(
    store: &CockpitStore,
    req: &Request,
    mode: &str,
    title: &str,
) -> Response {
    let authed = has_valid_ui_cookie(req.headers(), store)
        || has_valid_token_header_or_query(req.headers(), req.uri().query(), store);
    if !authed {
        return unauthorized_ui_html(store.port);
    }
    let html = mcp_server::render_standalone_view_html(mode, title, store.port);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

async fn get_ui_radar(State(store): State<CockpitStore>, req: Request) -> Response {
    serve_standalone_ui(&store, &req, "radar", "Attention Radar")
}

async fn get_ui_projects(State(store): State<CockpitStore>, req: Request) -> Response {
    serve_standalone_ui(&store, &req, "projects", "Projects Switchboard")
}

async fn get_ui_todos(State(store): State<CockpitStore>, req: Request) -> Response {
    serve_standalone_ui(&store, &req, "todos", "Todos Workspace")
}

async fn post_cockpit_pair(
    State(store): State<CockpitStore>,
    Json(req): Json<BridgeHookRequest>,
) -> ApiResult<Value> {
    run_blocking(move || store.handle_bridge_hook(req)).await
}

async fn get_bridge_status(
    State(store): State<CockpitStore>,
    Query(q): Query<BridgeStatusQuery>,
) -> ApiResult<BridgeStatus> {
    run_blocking(move || store.get_bridge_status(q.probe, q.project.as_deref())).await
}

async fn post_bridge_launch(
    State(store): State<CockpitStore>,
    Json(req): Json<BridgeLaunchRequest>,
) -> ApiResult<BridgeLaunchResponse> {
    run_blocking(move || store.launch_bridge_conversation(req)).await
}

async fn post_bridge_dismiss(
    State(store): State<CockpitStore>,
    Json(req): Json<BridgeDismissRequest>,
) -> ApiResult<BridgeStatus> {
    run_blocking(move || store.dismiss_bridge_sessions(req)).await
}

async fn get_cockpit_snapshot(
    State(store): State<CockpitStore>,
    Query(query): Query<CockpitSearchQuery>,
) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.build_cockpit_snapshot(query.q.as_deref(), None)).await
}

async fn get_hud_slim_snapshot(State(store): State<CockpitStore>) -> ApiResult<HudSlimSnapshot> {
    run_blocking(move || store.build_hud_slim_snapshot()).await
}

async fn get_cockpit_token_burn(
    State(store): State<CockpitStore>,
    Query(query): Query<TokenBurnQuery>,
) -> ApiResult<TokenBurnSnapshot> {
    let force = query.refresh.unwrap_or(0) != 0;
    run_blocking(move || Ok(store.get_token_burn_snapshot(force))).await
}

async fn post_cockpit_carbon_cap(
    State(store): State<CockpitStore>,
    Json(req): Json<CarbonCapRequest>,
) -> ApiResult<TokenBurnSnapshot> {
    run_blocking(move || store.set_carbon_chat_cap(req.cap)).await
}

async fn post_cockpit_active_window(
    State(store): State<CockpitStore>,
    Json(req): Json<ActiveWindowRequest>,
) -> ApiResult<TokenBurnSnapshot> {
    run_blocking(move || store.set_active_window_mins(req.window_mins)).await
}

async fn post_cockpit_config(
    State(store): State<CockpitStore>,
    Json(req): Json<CockpitSeedRequest>,
) -> ApiResult<CockpitFocusState> {
    run_blocking(move || store.seed_cockpit_config(req)).await
}

async fn post_cockpit_ask(
    State(store): State<CockpitStore>,
    Json(req): Json<AskArchitectRequest>,
) -> ApiResult<AskArchitectOutcome> {
    match ask_architect_async(store, req).await {
        Ok(outcome) => Ok(Json(outcome)),
        Err(msg) => Err(map_store_err(msg)),
    }
}

async fn post_cockpit_ask_resolve(
    State(store): State<CockpitStore>,
    Json(req): Json<AskResolveRequest>,
) -> ApiResult<AskArchitectCard> {
    run_blocking(move || store.resolve_cockpit_ask(req)).await
}

async fn post_cockpit_todos(
    State(store): State<CockpitStore>,
    Json(req): Json<TodosMutateRequest>,
) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.mutate_cockpit_todos_and_emit(req)).await
}

async fn post_cockpit_focus(
    State(store): State<CockpitStore>,
    Json(req): Json<CockpitFocusOpRequest>,
) -> ApiResult<CockpitFocusState> {
    run_blocking(move || store.mutate_cockpit_focus(req)).await
}

async fn post_cockpit_thread(
    State(store): State<CockpitStore>,
    Json(req): Json<ThreadMutationRequest>,
) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.mutate_cockpit_thread(req)).await
}

async fn post_cockpit_sweep(State(store): State<CockpitStore>) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.sweep_stale_done_threads()).await
}

async fn post_cockpit_close_triage(
    State(store): State<CockpitStore>,
    Json(req): Json<CloseTriageActionRequest>,
) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.execute_close_triage(req)).await
}

async fn post_cockpit_project_state(
    State(store): State<CockpitStore>,
    Json(req): Json<ProjectLifecycleRequest>,
) -> ApiResult<CockpitFullSnapshot> {
    run_blocking(move || store.set_cockpit_project_lifecycle(req)).await
}

async fn post_mcp(
    State(store): State<CockpitStore>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    if let Some(async_resp) = mcp_server::maybe_handle_async_ask_rpc(&store, &payload).await {
        return (StatusCode::OK, Json(async_resp)).into_response();
    }
    let res =
        tokio::task::spawn_blocking(move || mcp_server::handle_mcp_payload(&store, payload)).await;
    match res {
        Ok(Some(resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => map_store_err(format!("MCP worker panic: {e}")).into_response(),
    }
}

async fn get_mcp() -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({ "error": "Use POST /mcp for Streamable HTTP JSON-RPC 2.0 requests" })),
    )
}

async fn delete_mcp() -> impl IntoResponse {
    StatusCode::NO_CONTENT
}

async fn sse_events(
    State(store): State<CockpitStore>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = store.subscribe_events();
    let hello = store.server_hello_event();
    let hello_json = serde_json::to_string(&hello).unwrap_or_else(|_| "{}".to_string());
    let initial = futures_util::stream::once(async move {
        Ok::<Event, Infallible>(Event::default().event(&hello.kind).data(hello_json))
    });
    let updates = BroadcastStream::new(rx).filter_map(|msg| async move {
        match msg {
            Ok(ev) => {
                let json = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                Some(Ok(Event::default().event(&ev.kind).data(json)))
            }
            Err(_) => None,
        }
    });
    Sse::new(initial.chain(updates)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ask_architect_oneshot_resolves_same_turn_and_parks_on_timeout() {
        let dir = std::env::temp_dir().join(format!("agy_cockpit_ask_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = CockpitStore::init(dir.join("cockpit.db"), 4320).unwrap();

        let st_wait = store.clone();
        let handle = tokio::spawn(async move {
            ask_architect_async(
                st_wait,
                AskArchitectRequest {
                    project: "AgyCockpit".into(),
                    question: "Separate HUD binary?".into(),
                    option_a: "Separate agy-hud.exe".into(),
                    option_b: "In-process thread".into(),
                    timeout_secs: Some(10),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        let open_asks = store.list_cockpit_asks(false).unwrap();
        assert_eq!(open_asks.len(), 1);
        assert!(open_asks[0].live_waiting);

        store
            .resolve_cockpit_ask(AskResolveRequest {
                ask_id: open_asks[0].ask_id.clone(),
                choice: "a".into(),
                note: "Keep :4320 crash-isolated".into(),
            })
            .unwrap();

        let outcome = handle.await.unwrap();
        assert_eq!(outcome.status, "answered");
        assert_eq!(outcome.choice, "a");
        assert_eq!(outcome.option_chosen, "Separate agy-hud.exe");

        let parked_out = ask_architect_async(
            store.clone(),
            AskArchitectRequest {
                project: "VectorCore".into(),
                question: "Tile stride 64KB or 128KB?".into(),
                option_a: "64KB".into(),
                option_b: "128KB".into(),
                timeout_secs: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(parked_out.status, "parked");

        let _ = std::fs::remove_dir_all(&dir);
    }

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
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && !buf.is_empty() => break,
                    Err(e) => panic!("read error: {e}"),
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        };

        let r_health = send("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_health.starts_with("HTTP/1.1 200"));

        let r_evil_host = send("GET /api/health HTTP/1.1\r\nHost: evil.tld:4320\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_evil_host.starts_with("HTTP/1.1 403"));

        let r_null_origin = send("GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: null\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_null_origin.starts_with("HTTP/1.1 403"));

        let r_no_tok = send("GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_no_tok.starts_with("HTTP/1.1 401"));

        let r_ok_tok = send(format!("GET /api/cockpit/hud HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nX-Agy-Token: {token}\r\nConnection: close\r\n\r\n")).await;
        assert!(r_ok_tok.starts_with("HTTP/1.1 200"));

        let r_sse_no_tok = send("GET /api/events HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: null\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_sse_no_tok.starts_with("HTTP/1.1 403"));

        // Read only response headers on open SSE stream (never read_to_end on keep-alive SSE).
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
        assert!(sse_hdrs.starts_with("HTTP/1.1 200"), "SSE headers: {sse_hdrs}");
        assert!(
            sse_hdrs.to_ascii_lowercase().contains("access-control-allow-origin: *"),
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
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && !buf.is_empty() => break,
                    Err(e) => panic!("read error: {e}"),
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        };

        // 1. Unauthenticated /ui/radar returns 401
        let r_unauth = send("GET /ui/radar HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n".into()).await;
        assert!(r_unauth.starts_with("HTTP/1.1 401"), "got: {r_unauth}");

        // 2. Mint ticket requires X-Agy-Token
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

        // 3. Exchange single-use ticket -> 303 + HttpOnly SameSite=Strict cookie
        let r_launch = send(format!(
            "GET {launch_path} HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n"
        )).await;
        assert!(r_launch.starts_with("HTTP/1.1 303"), "got: {r_launch}");
        assert!(r_launch.to_ascii_lowercase().contains("location: /ui/projects"));
        let set_cookie = r_launch
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
            .expect("missing Set-Cookie header");
        assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict") && set_cookie.contains("Path=/"));
        let cookie_pair = set_cookie
            .split_once(':')
            .unwrap()
            .1
            .trim()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        // 4. Replaying same ticket fails with 401
        let r_replay = send(format!(
            "GET {launch_path} HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nConnection: close\r\n\r\n"
        )).await;
        assert!(r_replay.starts_with("HTTP/1.1 401"), "ticket replay must fail, got: {r_replay}");

        // 5. Cookie grants access to /ui/projects and browser POST /mcp
        let r_proj = send(format!(
            "GET /ui/projects HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n"
        )).await;
        assert!(r_proj.starts_with("HTTP/1.1 200"));
        assert!(!r_proj.contains(&token), "standalone HTML must not leak auth.token");

        let rpc_body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let r_mcp_no_cookie = send(format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: http://127.0.0.1:4320\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rpc_body}",
            rpc_body.len()
        )).await;
        assert!(r_mcp_no_cookie.starts_with("HTTP/1.1 401"), "browser /mcp without cookie must be 401");

        let r_mcp_cookie = send(format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:4320\r\nOrigin: http://127.0.0.1:4320\r\nCookie: {cookie_pair}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rpc_body}",
            rpc_body.len()
        )).await;
        assert!(r_mcp_cookie.starts_with("HTTP/1.1 200"), "browser /mcp with cookie must be 200");

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
