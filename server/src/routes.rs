//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      server/src/routes.rs
//!
//! 1. RESPONSIBILITY:
//!    - Axum HTTP REST, standalone `/ui/*` views, Server-Sent Events (`/api/events`), and Streamable HTTP MCP (`/mcp`) router for `agy-cockpit-server` (`127.0.0.1:4320`).
//! 2. SCOPE & BOUNDARIES:
//!    - Owns: `build_router`, `ApiError`, `ApiResult`, `map_store_err`, `run_blocking`, and all `/api/cockpit/*`, `/api/bridge/*`, `/api/events`, `/ui/*`, and `/mcp` handlers.
//!    - Excludes: Loopback `Host`/`Origin`/token/cookie security middleware (`routes_security.rs`) and JSON-RPC 2.0 tool execution (`mcp_server.rs`).
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Offload synchronous SQLite/RPC store calls onto `tokio::task::spawn_blocking` while keeping `ask_architect` awaiting asynchronously without pinning worker threads.
//!    - Never embed `auth.token` in standalone browser `/ui/*` HTML responses or expose `ANTIGRAVITY_CSRF_TOKEN` in any endpoint DTO.
//! 4. DATA & MUTABILITY:
//!    - Shares cloned `CockpitStore` via Axum `State<CockpitStore>` and streams `BroadcastStream<SseEvent>` on `/api/events`.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Verified via `cargo clippy -p agy-cockpit-server --all-targets -- -D warnings` and `ask_architect_oneshot_resolves_same_turn_and_parks_on_timeout` integration tests.

use std::convert::Infallible;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware,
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
use crate::agy_hygiene::{
    CloseTriageActionRequest, ProjectLifecycleRequest, ThreadMutationRequest,
};
use crate::agy_todos::TodosMutateRequest;
use crate::agy_token_burn::TokenBurnSnapshot;
use crate::antigravity_bridge::{
    BridgeDismissRequest, BridgeHookRequest, BridgeLaunchRequest, BridgeLaunchResponse,
    BridgeStatus,
};
use crate::mcp_server;
use crate::routes_security::{
    UI_SESSION_COOKIE, enforce_local_security, extract_query_param,
    has_valid_token_header_or_query, has_valid_ui_cookie, is_allowed_origin, unauthorized_ui_html,
};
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
pub struct FrontierCapRequest {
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
        .route(
            "/api/cockpit/token_burn/window",
            post(post_cockpit_active_window),
        )
        .route("/api/cockpit/config", post(post_cockpit_config))
        .route("/api/cockpit/ask", post(post_cockpit_ask))
        .route("/api/cockpit/ask/resolve", post(post_cockpit_ask_resolve))
        .route("/api/cockpit/todos", post(post_cockpit_todos))
        .route("/api/cockpit/focus", post(post_cockpit_focus))
        .route("/api/cockpit/thread", post(post_cockpit_thread))
        .route("/api/cockpit/sweep", post(post_cockpit_sweep))
        .route("/api/cockpit/close_triage", post(post_cockpit_close_triage))
        .route(
            "/api/cockpit/projects/state",
            post(post_cockpit_project_state),
        )
        .route("/mcp", post(post_mcp).get(get_mcp).delete(delete_mcp))
        .layer(cors)
        .layer(middleware::from_fn_with_state(
            store.clone(),
            enforce_local_security,
        ))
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

async fn get_ui_root() -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, "/ui/radar")]).into_response()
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

fn serve_standalone_ui(store: &CockpitStore, req: &Request, mode: &str, title: &str) -> Response {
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
    Json(req): Json<FrontierCapRequest>,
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
        let dir =
            std::env::temp_dir().join(format!("agy_cockpit_ask_test_{}", std::process::id()));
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
}
