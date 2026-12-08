use thiserror::Error;

/// Domain and infrastructure errors for `douyin-mcp-browser`.
///
/// Error messages are intentionally sanitized and must never include raw
/// cookies, session tokens, or sensitive profile file contents.
#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("invalid account_id '{0}': must be 1..=64 ASCII characters matching [a-zA-Z0-9_-]")]
    InvalidAccountId(String),

    #[error("chrome/chromium executable not found: {0}")]
    ChromeNotFound(String),

    #[error("invalid CDP endpoint: {0}")]
    InvalidEndpoint(String),

    #[error("invalid browser launch configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid publish request input: {0}")]
    InvalidInput(String),

    #[error("invalid selector ruleset: {0}")]
    InvalidSelectorRuleset(String),

    #[error("failed to launch browser: {0}")]
    LaunchFailed(String),

    #[error("failed to attach to CDP endpoint: {0}")]
    AttachFailed(String),

    #[error("navigation to '{url}' failed: {message}")]
    NavigationFailed { url: String, message: String },

    #[error("script evaluation failed: {0}")]
    EvaluationFailed(String),

    #[error("element not found for selector '{0}'")]
    ElementNotFound(String),

    #[error("browser interaction failed: {0}")]
    InteractionFailed(String),

    #[error("profile error: {0}")]
    ProfileError(String),

    #[error("account lock error: {0}")]
    LockError(String),

    #[error("timed out waiting for authentication after {timeout_secs}s")]
    AuthTimeout { timeout_secs: u64 },

    #[error("human intervention required: {reason}")]
    NeedsIntervention { reason: String },

    #[error("publish job not found: '{0}'")]
    JobNotFound(String),

    #[error("illegal publish job state transition: '{from}' -> '{to}'")]
    InvalidStateTransition { from: String, to: String },

    #[error("invalid publish job operation: {0}")]
    InvalidJobOperation(String),

    #[error("publish job store error: {0}")]
    JobStoreError(String),

    #[error("browser driver session is closed")]
    Closed,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type BrowserResult<T> = Result<T, BrowserError>;
