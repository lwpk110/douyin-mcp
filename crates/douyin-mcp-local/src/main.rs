use clap::Parser;
use douyin_mcp_local::{
    config::{LocalCliArgs, LocalConfig},
    run_stdio_server,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // CRITICAL for stdio MCP servers: never emit tracing logs to stdout.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = LocalCliArgs::parse();
    let config = LocalConfig::from_args(args);
    run_stdio_server(config).await
}
