use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use content_mcp_node::{NodeConfig, NodeRuntime};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "content-mcp-node",
    version,
    about = "Execution node connecting outbound via reverse WebSocket to content-mcp-server"
)]
struct Args {
    /// Control plane reverse WebSocket URL (e.g. ws://127.0.0.1:8080/ws/node).
    #[arg(long, env = "CONTENT_MCP_SERVER_WS_URL")]
    server_url: String,

    /// Unique node identifier.
    #[arg(long, env = "CONTENT_MCP_NODE_ID", default_value = "local-node-1")]
    node_id: String,

    /// Bearer token for authenticating this node against `/ws/node`.
    #[arg(long, env = "CONTENT_MCP_NODE_TOKEN")]
    token: String,

    /// Local data directory for 0700 profiles, encrypted credentials, and SHA-256 media cache.
    #[arg(long, env = "CONTENT_MCP_NODE_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Heartbeat interval in seconds.
    #[arg(long, default_value_t = 15)]
    heartbeat_interval_secs: u64,

    /// Initial reconnect backoff in milliseconds.
    #[arg(long, default_value_t = 500)]
    reconnect_interval_ms: u64,

    /// Whether this node can open headed browsers for interactive auth/L3 automation.
    #[arg(long, default_value_t = true)]
    headed_browser: bool,

    /// Optional directory containing hot-reloadable YAML/JSON declarative plugins.
    #[arg(long, env = "CONTENT_MCP_DECLARATIVE_DIR")]
    declarative_dir: Option<PathBuf>,

    /// Optional YAML/JSON config file mounting external cross-language MCP plugins.
    #[arg(long, env = "CONTENT_MCP_EXTERNAL_PLUGINS_CONFIG")]
    external_plugins_config: Option<PathBuf>,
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
    let config = NodeConfig {
        server_ws_url: args.server_url,
        node_id: args.node_id,
        node_token: args.token,
        data_dir: args.data_dir.unwrap_or_else(NodeConfig::default_data_dir),
        heartbeat_interval: Duration::from_secs(args.heartbeat_interval_secs),
        reconnect_backoff: Duration::from_millis(args.reconnect_interval_ms),
        supports_headed_browser: args.headed_browser,
    };

    let runtime = NodeRuntime::with_default_plugins(config)?;
    let cancel = CancellationToken::new();

    if let Some(dir) = args.declarative_dir {
        let reloader = runtime.load_declarative_dir(dir)?;
        let watch_cancel = cancel.child_token();
        tokio::spawn(async move {
            reloader
                .watch_until_cancelled(Duration::from_secs(5), watch_cancel)
                .await;
        });
    }

    let ext_mgr = if let Some(cfg_path) = args.external_plugins_config {
        Some(runtime.load_external_plugins(&cfg_path).await?)
    } else {
        None
    };

    let cancel_sig = cancel.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        cancel_sig.cancel();
    });

    runtime.run_until_cancelled(cancel).await;
    if let Some(mgr) = ext_mgr {
        mgr.shutdown_all().await;
    }
    Ok(())
}
