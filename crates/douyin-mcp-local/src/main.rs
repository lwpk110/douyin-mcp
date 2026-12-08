use clap::Parser;
use douyin_mcp_local::{
    config::{LocalCliArgs, LocalConfig, LocalSubcommand},
    publish::run_publish_cli,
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

    let mut args = LocalCliArgs::parse();
    let command = args.command.take();
    let config = LocalConfig::from_args(args);

    match command {
        Some(LocalSubcommand::Publish { action }) => run_publish_cli(config, action).await,
        None => run_stdio_server(config).await,
    }
}
