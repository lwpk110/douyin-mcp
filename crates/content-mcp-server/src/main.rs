use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use content_mcp_core::PluginRegistry;
use content_mcp_server::{spawn_control_plane, ContentMcpServer, ControlPlaneState, NodeHub};
use content_mcp_storage::{SqliteStorage, Storage};
use rmcp::{transport::io::stdio, ServiceExt};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "content-mcp-server",
    version,
    about = "Control plane MCP server (Streamable HTTP/SSE + stdio) and reverse WS node hub"
)]
struct Args {
    /// Run in local stdio MCP mode instead of HTTP/SSE server mode.
    #[arg(long, default_value_t = false)]
    stdio: bool,

    /// HTTP listen address (e.g. 127.0.0.1:8080).
    #[arg(long, env = "CONTENT_MCP_BIND", default_value = "127.0.0.1:8080")]
    bind: String,

    /// Path to SQLite database file.
    #[arg(long, env = "CONTENT_MCP_DB_PATH", default_value = "./content-mcp.db")]
    db_path: PathBuf,

    /// Shared bearer token authenticating execution nodes on `/ws/node`.
    #[arg(long, env = "CONTENT_MCP_NODE_TOKEN", default_value = "dev-node-token")]
    node_token: String,

    /// Optional bootstrap tenant id created on startup.
    #[arg(long, env = "CONTENT_MCP_BOOTSTRAP_TENANT", default_value = "default")]
    bootstrap_tenant: String,

    /// Optional bootstrap tenant API key registered on startup.
    #[arg(long, env = "CONTENT_MCP_BOOTSTRAP_API_KEY")]
    bootstrap_api_key: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&args.db_path)?);
    storage
        .upsert_tenant(&args.bootstrap_tenant, &args.bootstrap_tenant)
        .await?;
    if let Some(ref key) = args.bootstrap_api_key {
        storage
            .create_api_key(&args.bootstrap_tenant, key, "bootstrap")
            .await?;
    }

    let registry = PluginRegistry::new();

    if args.stdio {
        let state = Arc::new(ControlPlaneState {
            storage: Arc::clone(&storage),
            hub: NodeHub::new(storage),
            registry,
            node_token: args.node_token,
            default_tenant_id: args.bootstrap_tenant,
        });
        let server = ContentMcpServer::new(state);
        let running = server.serve(stdio()).await?;
        running.waiting().await?;
        return Ok(());
    }

    let handle = spawn_control_plane(
        &args.bind,
        storage,
        registry,
        args.node_token,
        args.bootstrap_tenant,
    )
    .await?;

    tracing::info!(
        addr = %handle.addr,
        mcp_url = %handle.mcp_url,
        ws_node_url = %handle.ws_node_url,
        "content-mcp-server listening"
    );

    tokio::signal::ctrl_c().await?;
    handle.shutdown().await;
    Ok(())
}
