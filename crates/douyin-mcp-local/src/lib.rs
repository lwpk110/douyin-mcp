pub mod auth;
pub mod cli;
pub mod config;
pub mod federation;
pub mod guard;
pub mod mcp;
pub mod publish;
pub mod services;
pub mod tls;

use std::sync::Arc;

use anyhow::Context as _;
use rmcp::ServiceExt;

use crate::{
    auth::AuthManager,
    cli::{probe_capabilities, resolve_cli_path, CliRunner},
    config::LocalConfig,
    federation::CloudFederation,
    guard::WriteGuard,
    mcp::LocalMcpServer,
    publish::{build_publish_manager, OpenCliReadbackProvider},
    tls::ensure_rustls_provider,
};

/// Build all local subsystems, probe `douyin-open-cli`, optionally connect to
/// `douyin-mcp-cloud` (with strict timeout + graceful degradation), and return
/// the ready `LocalMcpServer` plus shutdown handles.
pub async fn build_local_server(
    config: LocalConfig,
) -> anyhow::Result<(LocalMcpServer, Arc<AuthManager>, Arc<CloudFederation>)> {
    ensure_rustls_provider();

    let (cli_path, cli_source) =
        resolve_cli_path(config.cli_path.as_deref()).context("failed to locate douyin-open-cli")?;

    let runner = Arc::new(
        CliRunner::new(
            cli_path,
            cli_source,
            config.profile.clone(),
            &config.data_dir,
            config.cli_timeout,
        )
        .context("failed to initialize CLI runner")?,
    );

    let capabilities = probe_capabilities(&runner)
        .await
        .context("failed to probe douyin-open-cli capabilities")?;

    tracing::info!(
        cli_version = %capabilities.cli_version,
        cli_path = %capabilities.cli_path,
        read_only = config.read_only,
        supports_write_commands = capabilities.supports_write_commands,
        "probed douyin-open-cli capabilities"
    );

    let auth = Arc::new(AuthManager::new(runner.clone(), config.no_browser));
    let write_guard = Arc::new(WriteGuard::new(runner.clone(), config.read_only));
    let federation = Arc::new(
        CloudFederation::connect(
            config.cloud_url.as_deref(),
            config.cloud_token.as_deref(),
            config.cloud_timeout,
        )
        .await,
    );

    let readback_provider = Arc::new(OpenCliReadbackProvider::new(auth.clone(), runner.clone()));
    let publish_manager = Arc::new(build_publish_manager(
        &config.data_dir,
        Some(readback_provider),
    )?);

    let server = LocalMcpServer::with_publish_manager(
        runner,
        auth.clone(),
        write_guard,
        federation.clone(),
        publish_manager,
        capabilities,
        config.data_dir,
        config.read_only,
    );

    Ok((server, auth, federation))
}

/// Serve `LocalMcpServer` over MCP stdio transport (logs strictly on stderr).
pub async fn run_stdio_server(config: LocalConfig) -> anyhow::Result<()> {
    let (server, auth, federation) = build_local_server(config).await?;
    let service = server
        .serve(rmcp::transport::stdio())
        .await
        .context("failed to start MCP stdio server")?;
    let _quit = service.waiting().await?;
    auth.stop_active_session().await;
    federation.shutdown().await;
    Ok(())
}
