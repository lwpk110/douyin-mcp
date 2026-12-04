use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use directories::ProjectDirs;

/// CLI flags and environment variables for `douyin-mcp-local`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "douyin-mcp-local",
    version,
    about = "Local stdio MCP bridge wrapping douyin-open-cli and federating to douyin-mcp-cloud"
)]
pub struct LocalCliArgs {
    /// Explicit path to the `douyin-open-cli` executable.
    #[arg(long, env = "DOUYIN_OPEN_CLI_BIN")]
    pub cli_path: Option<PathBuf>,

    /// Optional profile name for isolated plaintext auth storage (`DOUYIN_OPEN_CLI_AUTH_DIR`).
    /// When omitted, `douyin-open-cli` uses the OS native encrypted credential store.
    #[arg(long, env = "DOUYIN_PROFILE")]
    pub profile: Option<String>,

    /// Override local data directory used for snapshots and profile directories.
    #[arg(long, env = "DOUYIN_MCP_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Remote `douyin-mcp-cloud` Streamable HTTP MCP URL (e.g. https://cloud.example.com/mcp).
    #[arg(long, env = "DOUYIN_PRO_URL")]
    pub cloud_url: Option<String>,

    /// Bearer subscription token for `douyin-mcp-cloud`.
    #[arg(long, env = "DOUYIN_PRO_TOKEN")]
    pub cloud_token: Option<String>,

    /// Hide and reject all non-read-only tools (logout, write actions).
    #[arg(long, default_value_t = false)]
    pub read_only: bool,

    /// Do not automatically open the system browser for the ephemeral QR login page.
    #[arg(long, default_value_t = false)]
    pub no_browser: bool,

    /// Strict timeout (ms) when federating to `douyin-mcp-cloud`.
    #[arg(long, default_value_t = 3000)]
    pub cloud_timeout_ms: u64,

    /// Timeout (ms) for invoking local `douyin-open-cli` commands.
    #[arg(long, default_value_t = 15000)]
    pub cli_timeout_ms: u64,
}

/// Resolved runtime configuration for `douyin-mcp-local`.
#[derive(Debug, Clone)]
pub struct LocalConfig {
    pub cli_path: Option<PathBuf>,
    pub profile: Option<String>,
    pub data_dir: PathBuf,
    pub cloud_url: Option<String>,
    pub cloud_token: Option<String>,
    pub read_only: bool,
    pub no_browser: bool,
    pub cloud_timeout: Duration,
    pub cli_timeout: Duration,
}

impl LocalConfig {
    pub fn from_args(args: LocalCliArgs) -> Self {
        let data_dir = args.data_dir.unwrap_or_else(default_local_data_dir);

        let cloud_url = args
            .cloud_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let cloud_token = args
            .cloud_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let profile = args
            .profile
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Self {
            cli_path: args.cli_path,
            profile,
            data_dir,
            cloud_url,
            cloud_token,
            read_only: args.read_only,
            no_browser: args.no_browser,
            cloud_timeout: Duration::from_millis(args.cloud_timeout_ms.max(100)),
            cli_timeout: Duration::from_millis(args.cli_timeout_ms.max(500)),
        }
    }
}

pub fn default_local_data_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("io", "douyin-mcp", "douyin-mcp-local") {
        proj.data_local_dir().to_path_buf()
    } else {
        std::env::temp_dir().join("douyin-mcp-local")
    }
}
