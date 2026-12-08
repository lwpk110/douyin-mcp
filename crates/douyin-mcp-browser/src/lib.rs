//! Self-hosted, deterministic browser automation driver and Creator Center
//! authentication sniffer for `douyin-mcp` (ADR-0001 Phase 1).

pub mod auth;
pub mod cdp;
pub mod driver;
pub mod error;
pub mod mock;
pub mod profile;

pub use auth::{
    classify_auth_state, AuthSniffConfig, AuthSniffer, AuthState, CREATOR_UPLOAD_URL,
    UPLOAD_INPUT_SELECTOR,
};
pub use cdp::{
    build_launch_args, discover_chrome_binary, validate_cdp_endpoint, BrowserLaunchMode,
    CdpBrowserDriver, CdpConfig, DEFAULT_NAVIGATION_TIMEOUT, DEFAULT_WINDOW_SIZE, ENV_CHROME_BIN,
    ENV_CHROME_PATH_FALLBACK,
};
pub use driver::BrowserDriver;
pub use error::{BrowserError, BrowserResult};
pub use mock::{MockBrowserDriver, MockPageState};
pub use profile::{
    default_browser_data_dir, AccountId, AccountLockGuard, ProfileManager, MAX_ACCOUNT_ID_LEN,
};
