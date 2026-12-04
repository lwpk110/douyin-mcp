pub mod auth;
pub mod engine;
pub mod server;
pub mod skills;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{middleware, routing::get, Json, Router};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{
    auth::{bearer_auth_middleware, QuotaLimits, TokenRegistry},
    server::{CloudMcpServer, CloudState},
};

/// Runtime configuration for `douyin-mcp-cloud`.
#[derive(Debug, Clone)]
pub struct CloudConfig {
    pub bind: String,
    pub tokens_spec: String,
    pub allowed_hosts: Vec<String>,
    pub quota_limits: QuotaLimits,
}

impl Default for CloudConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787".to_string(),
            tokens_spec: "demo-pro-key:pro,demo-free-key:free".to_string(),
            allowed_hosts: Vec::new(),
            quota_limits: QuotaLimits::default(),
        }
    }
}

/// Running cloud server handle (used both by the CLI binary and integration tests).
pub struct CloudServerHandle {
    pub addr: SocketAddr,
    pub mcp_url: String,
    pub health_url: String,
    pub cancellation_token: CancellationToken,
    pub task: JoinHandle<anyhow::Result<()>>,
}

impl CloudServerHandle {
    pub async fn shutdown(self) {
        self.cancellation_token.cancel();
        let _ = self.task.await;
    }
}

/// Build the Axum router and spawn the Streamable HTTP MCP server.
pub async fn spawn_cloud_server(config: CloudConfig) -> anyhow::Result<CloudServerHandle> {
    let registry = Arc::new(TokenRegistry::from_spec(&config.tokens_spec)?);
    if registry.is_empty() {
        anyhow::bail!("no valid tokens configured (set DOUYIN_CLOUD_TOKENS or --tokens)");
    }

    let state = Arc::new(CloudState::new(config.quota_limits));
    let ct = CancellationToken::new();

    let mut http_config =
        StreamableHttpServerConfig::default().with_cancellation_token(ct.child_token());
    if config.allowed_hosts.iter().any(|h| h == "*") {
        http_config = http_config.disable_allowed_hosts();
    } else if !config.allowed_hosts.is_empty() {
        http_config = http_config.with_allowed_hosts(config.allowed_hosts.clone());
    } else {
        // Default loopback hosts plus explicit bind host if non-loopback.
        let mut hosts = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if let Some((host, _)) = config.bind.rsplit_once(':') {
            let trimmed = host.trim_matches(['[', ']']);
            if !trimmed.is_empty() && !hosts.iter().any(|h| h == trimmed) {
                hosts.push(trimmed.to_string());
            }
        }
        http_config = http_config.with_allowed_hosts(hosts);
    }

    let session_manager = Arc::new(LocalSessionManager::default());
    let mcp_service: StreamableHttpService<CloudMcpServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(CloudMcpServer::new(state.clone())),
            session_manager,
            http_config,
        );

    let mcp_router =
        Router::new()
            .route_service("/mcp", mcp_service)
            .layer(middleware::from_fn_with_state(
                registry,
                bearer_auth_middleware,
            ));

    let app = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(json!({
                    "status": "ok",
                    "service": "douyin-mcp-cloud",
                }))
            }),
        )
        .merge(mcp_router);

    let listener = TcpListener::bind(&config.bind).await?;
    let addr = listener.local_addr()?;
    let mcp_url = format!("http://{addr}/mcp");
    let health_url = format!("http://{addr}/health");

    let shutdown_ct = ct.clone();
    let task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown_ct.cancelled_owned().await;
            })
            .await?;
        Ok(())
    });

    Ok(CloudServerHandle {
        addr,
        mcp_url,
        health_url,
        cancellation_token: ct,
        task,
    })
}
