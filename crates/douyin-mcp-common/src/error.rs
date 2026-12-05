use thiserror::Error;

/// Shared domain and validation errors across local and cloud MCP crates.
#[derive(Debug, Error)]
pub enum CommonError {
    #[error("validation error: {0}")]
    Validation(String),

    #[error("tier '{current}' cannot access '{required}' resource")]
    TierInsufficient { current: String, required: String },

    #[error("quota exceeded for tier '{tier}' (limit: {limit})")]
    QuotaExceeded { tier: String, limit: u32 },

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}
