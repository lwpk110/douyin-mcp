pub mod locator;
pub mod probe;
pub mod runner;

use thiserror::Error;

pub use locator::resolve_cli_path;
pub use probe::probe_capabilities;
pub use runner::{extract_log_id, write_bom_free_utf8_json, CliCommandOutput, CliRunner};

#[derive(Debug, Error)]
pub enum CliError {
    #[error("douyin-open-cli binary not found: {0}")]
    BinaryNotFound(String),

    #[error("invalid profile configuration: {0}")]
    InvalidProfile(String),

    #[error("failed to execute douyin-open-cli: {0}")]
    ExecutionFailed(String),

    #[error("douyin-open-cli timed out after {timeout_ms}ms while running `{command}`")]
    Timeout { command: String, timeout_ms: u64 },

    #[error("douyin-open-cli exited with code {exit_code}: {message}")]
    NonZeroExit {
        exit_code: i32,
        message: String,
        log_id: Option<String>,
    },

    #[error("douyin-open-cli returned invalid JSON (stdout: '{stdout}', stderr: '{stderr}')")]
    InvalidJson { stdout: String, stderr: String },

    #[error("capability probe failed: {0}")]
    ProbeFailed(String),
}
