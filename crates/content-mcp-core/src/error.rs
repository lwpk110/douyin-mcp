use thiserror::Error;

/// Unified error type across `content-mcp-core`, plugins, storage, node, and server.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("unsupported capability: {0}")]
    Unsupported(String),

    #[error("tier unavailable: {0}")]
    TierUnavailable(String),

    #[error("human intervention required: {0}")]
    InterventionRequired(String),

    #[error("media error: {0}")]
    Media(String),

    #[error("security error: {0}")]
    Security(String),

    #[error("plugin error ({plugin}): {message}")]
    Plugin { plugin: String, message: String },

    #[error("node offline or unreachable: {0}")]
    NodeUnavailable(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("timeout: {0}")]
    Timeout(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl CoreError {
    /// Whether an error from a higher execution tier (e.g. L1/L2) permits
    /// automatic fallback to a lower tier (e.g. L2/L3).
    ///
    /// Hard compliance rule: captcha / SMS / risk-control interventions MUST
    /// NEVER trigger automatic tier fallback or retry.
    pub fn allows_tier_fallback(&self) -> bool {
        matches!(
            self,
            Self::Unsupported(_) | Self::TierUnavailable(_) | Self::Timeout(_)
        )
    }
}

pub type CoreResult<T> = Result<T, CoreError>;
