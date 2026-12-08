//! Self-hosted, deterministic browser automation driver, Creator Center
//! authentication sniffer, human-like interaction primitives, layered selector
//! ruleset, full-chain publish executor, and persisted async job state machine
//! for `douyin-mcp` (ADR-0001 Phase 1–3).

pub mod auth;
pub mod cdp;
pub mod diagnostics;
pub mod driver;
pub mod error;
pub mod human;
pub mod job;
pub mod manager;
pub mod mock;
pub mod profile;
pub mod publisher;
pub mod selectors;

pub use auth::{
    classify_auth_state, AuthSniffConfig, AuthSniffer, AuthState, CREATOR_UPLOAD_URL,
    UPLOAD_INPUT_SELECTOR,
};
pub use cdp::{
    build_launch_args, chrome_binary_names_for, chrome_candidate_paths_for, discover_chrome_binary,
    discover_chrome_binary_with_lookup, sanitize_cdp_endpoint, validate_cdp_endpoint,
    BrowserLaunchMode, CdpBrowserDriver, CdpConfig, HostPlatform, DEFAULT_NAVIGATION_TIMEOUT,
    DEFAULT_WINDOW_SIZE, ENV_CHROME_BIN, ENV_CHROME_PATH, ENV_CHROME_PATH_FALLBACK,
};
pub use diagnostics::{
    capture_diagnostic_bundle, sanitize_diagnostic_text, sanitize_url, DiagnosticBundle,
    DiagnosticMetadata, StepTraceEntry,
};
pub use driver::BrowserDriver;
pub use error::{BrowserError, BrowserResult};
pub use human::{
    generate_mouse_trajectory, is_natural_pause_char, sample_delay_ms, HumanInteractor,
    HumanPacingConfig, PointerPoint,
};
pub use job::{
    derive_idempotency_key, JobStore, PostPublishReadback, PublishJobRecord, PublishJobState,
    StateTransitionRecord,
};
pub use manager::{
    BrowserDriverFactory, CdpBrowserDriverFactory, PostPublishReadbackProvider, PublishJobManager,
};
pub use mock::{MockBrowserDriver, MockPageState, MockSemanticElement};
pub use profile::{
    default_browser_data_dir, AccountId, AccountLockGuard, ProfileManager, MAX_ACCOUNT_ID_LEN,
};
pub use publisher::{
    PublishExecutor, PublishOutcome, PublishProgressEvent, PublishRequest, PublishResult,
    PublishStage, PublishVisibility, PublisherConfig, ALLOWED_VIDEO_EXTENSIONS, MAX_HASHTAGS,
    MAX_TITLE_CHARS,
};
pub use selectors::{
    order_candidates_layered, ResolvedElement, SelectorCandidate, SelectorRuleset,
    CREATOR_MANAGE_URL, CREATOR_MANAGE_URL_MARKER, DEFAULT_RULESET_VERSION,
};
