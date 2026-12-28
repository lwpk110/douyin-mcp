use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use content_mcp_core::PluginRegistry;
use content_mcp_declarative::PluginHotReloader;
use content_mcp_external_plugin::ExternalPluginManager;
use content_mcp_server::{
    spawn_control_plane_with_options, ContentMcpServer, ControlPlaneOptions, ControlPlaneState,
    NodeHub,
};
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

    /// Optional directory containing hot-reloadable YAML/JSON declarative plugins.
    #[arg(long, env = "CONTENT_MCP_DECLARATIVE_DIR")]
    declarative_dir: Option<PathBuf>,

    /// Optional YAML/JSON config file mounting external cross-language MCP plugins.
    #[arg(long, env = "CONTENT_MCP_EXTERNAL_PLUGINS_CONFIG")]
    external_plugins_config: Option<PathBuf>,

    /// Polling interval in seconds for hot-reloading declarative plugins.
    #[arg(long, default_value_t = 5)]
    reload_interval_secs: u64,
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
        let reloader = args.declarative_dir.map(|dir| {
            let r = PluginHotReloader::new(dir, registry.clone());
            let _ = r.reload_now();
            r
        });
        let external_manager = ExternalPluginManager::new();
        if let Some(ref cfg) = args.external_plugins_config {
            let _ = external_manager.mount_from_file(cfg, &registry).await;
        }
        let state = Arc::new(ControlPlaneState::with_extensions(
            Arc::clone(&storage),
            NodeHub::new(storage),
            registry,
            args.node_token,
            args.bootstrap_tenant,
            reloader,
            external_manager,
        ));
        let server = ContentMcpServer::new(state);
        let running = server.serve(stdio()).await?;
        running.waiting().await?;
        return Ok(());
    }

    let options = ControlPlaneOptions {
        declarative_dir: args.declarative_dir,
        external_plugins_config: args.external_plugins_config,
        reload_interval: Some(Duration::from_secs(args.reload_interval_secs.max(1))),
    };

    let handle = spawn_control_plane_with_options(
        &args.bind,
        storage,
        registry,
        args.node_token,
        args.bootstrap_tenant,
        options,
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
