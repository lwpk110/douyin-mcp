use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use directories::ProjectDirs;

/// Visibility options accepted by `douyin-mcp-local publish start --visibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PublishVisibilityArg {
    Public,
    Friends,
    Private,
}

/// Arguments for `douyin-mcp-local publish start`.
#[derive(Debug, Clone, Args)]
pub struct PublishStartArgs {
    /// Isolated browser profile account identifier (defaults to "default").
    #[arg(long, default_value = "default")]
    pub account_id: String,

    /// Path to the local video file (.mp4, .mov, .webm).
    #[arg(long = "video", alias = "video-path")]
    pub video: PathBuf,

    /// Video title.
    #[arg(long)]
    pub title: String,

    /// Optional video caption / description body.
    #[arg(long)]
    pub caption: Option<String>,

    /// Hashtag topics (repeatable, e.g. `--hashtag Rust --hashtag 抖音创作`).
    #[arg(long = "hashtag", alias = "hashtags")]
    pub hashtags: Vec<String>,

    /// Optional video visibility (`public`, `friends`, `private`).
    #[arg(long, value_enum)]
    pub visibility: Option<PublishVisibilityArg>,

    /// Optional caller-supplied idempotency key to prevent duplicate publishes.
    #[arg(long)]
    pub idempotency_key: Option<String>,

    /// Optional external Chrome DevTools Protocol endpoint (e.g. `http://127.0.0.1:9222`).
    #[arg(long)]
    pub cdp_endpoint: Option<String>,

    /// Return immediately after submitting the pending job without waiting for settlement.
    #[arg(long, default_value_t = false)]
    pub no_wait: bool,
}

/// Subcommands under `douyin-mcp-local publish`.
#[derive(Debug, Clone, Subcommand)]
pub enum PublishCliAction {
    /// Submit a self-hosted browser video publish job.
    Start(PublishStartArgs),
    /// Inspect persisted status, progress trail, and diagnostics of a publish job.
    Status {
        /// Publish job ID returned by `publish start`.
        #[arg(long)]
        job_id: String,
    },
    /// Resume a publish job paused in `needs_intervention`.
    Resume {
        /// Publish job ID to resume.
        #[arg(long)]
        job_id: String,
        /// Return immediately after resuming without waiting for settlement.
        #[arg(long, default_value_t = false)]
        no_wait: bool,
    },
    /// Cancel a publish job in a cancellable state.
    Cancel {
        /// Publish job ID to cancel.
        #[arg(long)]
        job_id: String,
    },
}

/// Optional CLI subcommands for `douyin-mcp-local`.
///
/// When omitted, `douyin-mcp-local` starts the default stdio MCP server.
#[derive(Debug, Clone, Subcommand)]
pub enum LocalSubcommand {
    /// Self-hosted browser video publishing commands (ADR-0001).
    Publish {
        #[command(subcommand)]
        action: PublishCliAction,
    },
}

/// CLI flags and environment variables for `douyin-mcp-local`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "douyin-mcp-local",
    version,
    about = "Local stdio MCP bridge wrapping douyin-open-cli, self-hosted browser publishing, and douyin-mcp-cloud federation"
)]
pub struct LocalCliArgs {
    /// Explicit path to the `douyin-open-cli` executable.
    #[arg(long, global = true, env = "DOUYIN_OPEN_CLI_BIN")]
    pub cli_path: Option<PathBuf>,

    /// Optional profile name for isolated plaintext auth storage (`DOUYIN_OPEN_CLI_AUTH_DIR`).
    /// When omitted, `douyin-open-cli` uses the OS native encrypted credential store.
    #[arg(long, global = true, env = "DOUYIN_PROFILE")]
    pub profile: Option<String>,

    /// Override local data directory used for snapshots, publish jobs, and profile directories.
    #[arg(long, global = true, env = "DOUYIN_MCP_DATA_DIR")]
    pub data_dir: Option<PathBuf>,

    /// Remote `douyin-mcp-cloud` Streamable HTTP MCP URL (e.g. https://cloud.example.com/mcp).
    #[arg(long, env = "DOUYIN_PRO_URL")]
    pub cloud_url: Option<String>,

    /// Bearer subscription token for `douyin-mcp-cloud`.
    #[arg(long, env = "DOUYIN_PRO_TOKEN")]
    pub cloud_token: Option<String>,

    /// Hide and reject all non-read-only tools and write actions (logout, publish, write_action).
    #[arg(long, global = true, default_value_t = false)]
    pub read_only: bool,

    /// Do not automatically open the system browser for the ephemeral QR login page.
    #[arg(long, global = true, default_value_t = false)]
    pub no_browser: bool,

    /// Strict timeout (ms) when federating to `douyin-mcp-cloud`.
    #[arg(long, default_value_t = 3000)]
    pub cloud_timeout_ms: u64,

    /// Timeout (ms) for invoking local `douyin-open-cli` commands.
    #[arg(long, global = true, default_value_t = 15000)]
    pub cli_timeout_ms: u64,

    /// Optional subcommand. When omitted, runs the stdio MCP server.
    #[command(subcommand)]
    pub command: Option<LocalSubcommand>,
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
