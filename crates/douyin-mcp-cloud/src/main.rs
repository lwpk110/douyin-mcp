use clap::Parser;
use douyin_mcp_cloud::{auth::QuotaLimits, spawn_cloud_server, CloudConfig};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "douyin-mcp-cloud",
    version,
    about = "Remote value-add Streamable HTTP MCP server for Douyin skills and analysis"
)]
struct Args {
    /// Listen address (e.g. 127.0.0.1:8787 or 0.0.0.0:8787; supports :0).
    #[arg(long, env = "DOUYIN_CLOUD_BIND", default_value = "127.0.0.1:8787")]
    bind: String,

    /// Comma-separated token:tier entries (e.g. demo-pro-key:pro,demo-free-key:free).
    #[arg(long, env = "DOUYIN_CLOUD_TOKENS")]
    tokens: Option<String>,

    /// Comma-separated allowed Host headers (use '*' to allow any host behind reverse proxy).
    #[arg(long, env = "DOUYIN_CLOUD_ALLOWED_HOSTS", value_delimiter = ',')]
    allowed_hosts: Vec<String>,

    /// Per-session skill load quota for free tier.
    #[arg(long, default_value_t = 3)]
    quota_free: u32,

    /// Per-session skill load quota for pro tier.
    #[arg(long, default_value_t = 50)]
    quota_pro: u32,

    /// Per-session skill load quota for enterprise tier.
    #[arg(long, default_value_t = 500)]
    quota_enterprise: u32,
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
    let Some(tokens_spec) = args.tokens else {
        anyhow::bail!(
            "DOUYIN_CLOUD_TOKENS or --tokens is required (format: token:tier,token2:tier2)"
        );
    };

    let config = CloudConfig {
        bind: args.bind,
        tokens_spec,
        allowed_hosts: args.allowed_hosts,
        quota_limits: QuotaLimits {
            free: args.quota_free,
            pro: args.quota_pro,
            enterprise: args.quota_enterprise,
        },
    };

    let handle = spawn_cloud_server(config).await?;
    tracing::info!(
        addr = %handle.addr,
        mcp_url = %handle.mcp_url,
        "douyin-mcp-cloud listening"
    );

    tokio::signal::ctrl_c().await?;
    tracing::info!("shutting down douyin-mcp-cloud");
    handle.shutdown().await;
    Ok(())
}
