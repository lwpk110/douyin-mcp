//! Control plane MCP server (`Streamable HTTP / SSE` + `stdio`) and reverse WebSocket node hub (ADR-0002).

pub mod hub;
pub mod mcp;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{ws::WebSocketUpgrade, State},
    http::{header::AUTHORIZATION, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use content_mcp_core::PluginRegistry;
use content_mcp_storage::Storage;
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

pub use hub::NodeHub;
pub use mcp::{ContentMcpServer, ControlPlaneState};

/// Handle to a running HTTP/WS control-plane server.
pub struct ServerHandle {
    pub addr: SocketAddr,
    pub mcp_url: String,
    pub ws_node_url: String,
    pub state: Arc<ControlPlaneState>,
    cancel: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    pub async fn shutdown(self) {
        self.cancel.cancel();
        let _ = self.join.await;
    }
}

/// Build and bind the control-plane HTTP + reverse WebSocket server.
pub async fn spawn_control_plane(
    bind: &str,
    storage: Arc<dyn Storage>,
    registry: PluginRegistry,
    node_token: String,
    default_tenant_id: String,
) -> anyhow::Result<ServerHandle> {
    let hub = NodeHub::new(Arc::clone(&storage));
    let state = Arc::new(ControlPlaneState {
        storage,
        hub,
        registry,
        node_token,
        default_tenant_id,
    });

    let cancel = CancellationToken::new();
    let mcp_state = Arc::clone(&state);
    let session_manager = Arc::new(LocalSessionManager::default());
    let mcp_service = StreamableHttpService::new(
        move || Ok(ContentMcpServer::new(Arc::clone(&mcp_state))),
        session_manager,
        StreamableHttpServerConfig::default().with_cancellation_token(cancel.child_token()),
    );

    let mcp_router =
        Router::new()
            .nest_service("/mcp", mcp_service)
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                tenant_api_key_auth,
            ));

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/ws/node", get(ws_node_handler))
        .with_state(Arc::clone(&state))
        .merge(mcp_router);

    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    let mcp_url = format!("http://{addr}/mcp");
    let ws_node_url = format!("ws://{addr}/ws/node");

    let serve_cancel = cancel.clone();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                serve_cancel.cancelled().await;
            })
            .await;
    });

    Ok(ServerHandle {
        addr,
        mcp_url,
        ws_node_url,
        state,
        cancel,
        join,
    })
}

async fn health_handler(State(state): State<Arc<ControlPlaneState>>) -> impl IntoResponse {
    let online = state.hub.online_node_ids().await;
    Json(json!({
        "status": "ok",
        "online_nodes": online.len(),
        "node_ids": online,
    }))
}

async fn ws_node_handler(
    State(state): State<Arc<ControlPlaneState>>,
    req_headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(token) = extract_bearer_token(&req_headers) else {
        return (StatusCode::UNAUTHORIZED, "missing node bearer token").into_response();
    };
    if token != state.node_token {
        return (StatusCode::UNAUTHORIZED, "invalid node bearer token").into_response();
    }
    let hub = state.hub.clone();
    ws.on_upgrade(move |socket| hub.handle_socket(socket))
        .into_response()
}

async fn tenant_api_key_auth(
    State(state): State<Arc<ControlPlaneState>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let api_key = extract_bearer_token(req.headers()).or_else(|| {
        req.headers()
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });

    let Some(raw_key) = api_key else {
        return (StatusCode::UNAUTHORIZED, "missing API key").into_response();
    };

    match state.storage.verify_api_key(raw_key).await {
        Ok(Some(tenant)) => {
            req.extensions_mut().insert(tenant);
            next.run(req).await
        }
        Ok(None) => (StatusCode::UNAUTHORIZED, "invalid API key").into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "auth verification error").into_response(),
    }
}

fn extract_bearer_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
        Some(token.trim())
    } else {
        None
    }
}
