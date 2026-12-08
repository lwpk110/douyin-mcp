use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};

/// Default Douyin Creator Center video upload page URL.
pub const CREATOR_UPLOAD_URL: &str = "https://creator.douyin.com/creator-micro/content/upload";

/// CSS selector used to detect the Creator Center video upload file input.
pub const UPLOAD_INPUT_SELECTOR: &str = "input[type='file']";

/// Classification of the Creator Center authentication state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AuthState {
    /// Active authenticated Creator Center session ready for upload.
    Authenticated,
    /// User login (e.g., QR scan) is required; sniffer will continue polling.
    AwaitingAuth { reason: String },
    /// Risk-control, CAPTCHA, slider, or SMS verification challenge detected.
    ///
    /// Per ADR-0001 compliance boundaries, the bot must NEVER attempt to solve
    /// or bypass these challenges and must immediately hand off to the user.
    NeedsIntervention { reason: String },
}

/// Configuration for [`AuthSniffer`].
#[derive(Debug, Clone)]
pub struct AuthSniffConfig {
    /// Target Creator Center URL to navigate to before sniffing.
    pub upload_url: String,
    /// Base interval between polls while waiting for login.
    pub poll_interval: Duration,
    /// Maximum randomized jitter added to `poll_interval` on each poll.
    pub jitter: Duration,
    /// Maximum wall-clock duration to wait for authentication before timing out.
    pub timeout: Duration,
}

impl Default for AuthSniffConfig {
    fn default() -> Self {
        Self {
            upload_url: CREATOR_UPLOAD_URL.to_string(),
            poll_interval: Duration::from_secs(2),
            jitter: Duration::from_millis(500),
            timeout: Duration::from_secs(180),
        }
    }
}

/// Risk-control / CAPTCHA / verification challenge markers in page text.
const INTERVENTION_TEXT_MARKERS: &[&str] = &[
    "安全验证",
    "滑块",
    "滑动验证",
    "拖动滑块",
    "请完成以下验证",
    "请完成安全验证",
    "请完成验证",
    "人机验证",
    "图形验证",
    "图形验证码",
    "短信验证",
    "二次验证",
    "身份验证",
    "账号存在安全风险",
    "账号异常",
    "访问受限",
    "访问频繁",
    "操作过于频繁",
    "风控",
    "verify you are human",
    "captcha",
];

/// Risk-control / verification markers in URLs.
const INTERVENTION_URL_MARKERS: &[&str] = &[
    "verifycenter",
    "captcha",
    "security-check",
    "risk-control",
    "/verify/",
];

/// Login / QR gate markers in page text.
const LOGIN_TEXT_MARKERS: &[&str] = &[
    "扫码登录",
    "抖音扫码",
    "手机扫码",
    "打开抖音",
    "密码登录",
    "验证码登录",
    "立即登录",
    "登录/注册",
    "我是创作者",
];

/// Login / SSO markers in URLs.
const LOGIN_URL_MARKERS: &[&str] = &[
    "/login",
    "passport.douyin.com",
    "sso.douyin.com",
    "creator.douyin.com/?",
];

/// Positive markers indicating an authenticated Creator Center upload workspace.
const AUTHENTICATED_TEXT_MARKERS: &[&str] = &[
    "上传视频",
    "点击上传",
    "拖拽视频",
    "发布视频",
    "高清发布",
    "作品管理",
];

/// Pure, deterministic classifier for Creator Center authentication state.
///
/// Classification priority:
/// 1. Risk-control / CAPTCHA / SMS challenge -> [`AuthState::NeedsIntervention`]
/// 2. Login / QR code gate -> [`AuthState::AwaitingAuth`]
/// 3. Creator Center upload workspace visible -> [`AuthState::Authenticated`]
/// 4. Transitional / loading page -> [`AuthState::AwaitingAuth`]
pub fn classify_auth_state(url: &str, page_text: &str, has_upload_control: bool) -> AuthState {
    let url_lower = url.to_ascii_lowercase();
    let text_lower = page_text.to_ascii_lowercase();

    // Priority 1: Risk control / CAPTCHA / verification challenge — NEVER bypass.
    if let Some(marker) = INTERVENTION_URL_MARKERS
        .iter()
        .find(|m| url_lower.contains(**m))
    {
        return AuthState::NeedsIntervention {
            reason: format!("risk-control or verification URL detected (marker: {marker})"),
        };
    }

    if let Some(marker) = INTERVENTION_TEXT_MARKERS
        .iter()
        .find(|m| page_text.contains(**m) || text_lower.contains(**m))
    {
        return AuthState::NeedsIntervention {
            reason: format!("risk-control or verification challenge detected (marker: {marker})"),
        };
    }

    // Priority 2: Login / QR gate.
    if let Some(marker) = LOGIN_URL_MARKERS.iter().find(|m| url_lower.contains(**m)) {
        return AuthState::AwaitingAuth {
            reason: format!("redirected to login page (marker: {marker})"),
        };
    }

    if let Some(marker) = LOGIN_TEXT_MARKERS.iter().find(|m| page_text.contains(**m)) {
        return AuthState::AwaitingAuth {
            reason: format!("login gate visible (marker: {marker})"),
        };
    }

    // Priority 3: Authenticated Creator Center upload page.
    let on_creator_workspace = url_lower.contains("creator.douyin.com/creator-micro/");
    let has_upload_text = AUTHENTICATED_TEXT_MARKERS
        .iter()
        .any(|m| page_text.contains(*m));

    if on_creator_workspace && (has_upload_control || has_upload_text) {
        return AuthState::Authenticated;
    }

    // Priority 4: Page still loading or transitional redirect.
    AuthState::AwaitingAuth {
        reason: "waiting for Douyin Creator Center upload controls to appear".to_string(),
    }
}

/// Automatic login-state sniffer for Douyin Creator Center (`creator.douyin.com`).
#[derive(Debug, Clone)]
pub struct AuthSniffer {
    config: AuthSniffConfig,
}

impl AuthSniffer {
    pub fn new(config: AuthSniffConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &AuthSniffConfig {
        &self.config
    }

    /// Inspect the current browser page once and classify its [`AuthState`].
    pub async fn inspect_once(&self, driver: &dyn BrowserDriver) -> BrowserResult<AuthState> {
        let url = driver.current_url().await?;
        let text = driver.page_text().await?;
        let has_upload_control = driver
            .query_exists(UPLOAD_INPUT_SELECTOR)
            .await
            .unwrap_or(false);

        let state = classify_auth_state(&url, &text, has_upload_control);
        debug!(
            url = %url,
            has_upload_control,
            ?state,
            "inspected Creator Center auth state"
        );
        Ok(state)
    }

    /// Navigate to the Creator Center upload page and poll until the user is
    /// authenticated, a risk-control challenge is detected, or the timeout elapses.
    ///
    /// `on_state` is invoked on the first observed state and whenever the state
    /// changes, allowing callers (e.g., Phase 3 job scheduler) to emit
    /// `awaiting_auth` -> `uploading` / `needs_intervention` transitions.
    pub async fn wait_for_auth<F>(
        &self,
        driver: &dyn BrowserDriver,
        mut on_state: F,
    ) -> BrowserResult<AuthState>
    where
        F: FnMut(&AuthState) + Send,
    {
        info!(
            upload_url = %self.config.upload_url,
            timeout_secs = self.config.timeout.as_secs(),
            "starting Creator Center automatic login sniffing"
        );

        driver.goto(&self.config.upload_url).await?;

        let deadline = Instant::now() + self.config.timeout;
        let mut last_state: Option<AuthState> = None;

        loop {
            let state = self.inspect_once(driver).await?;

            if last_state.as_ref() != Some(&state) {
                on_state(&state);
                last_state = Some(state.clone());
            }

            match state {
                AuthState::Authenticated => {
                    info!("Creator Center session authenticated");
                    return Ok(AuthState::Authenticated);
                }
                AuthState::NeedsIntervention { ref reason } => {
                    warn!(reason = %reason, "Creator Center requires human intervention");
                    return Ok(state);
                }
                AuthState::AwaitingAuth { .. } => {
                    let now = Instant::now();
                    if now >= deadline {
                        let timeout_secs = self.config.timeout.as_secs();
                        warn!(timeout_secs, "timed out waiting for Creator Center login");
                        return Err(BrowserError::AuthTimeout { timeout_secs });
                    }

                    let delay = self
                        .next_poll_delay()
                        .min(deadline.saturating_duration_since(now));
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    fn next_poll_delay(&self) -> Duration {
        let jitter_ms = self.config.jitter.as_millis() as u64;
        if jitter_ms == 0 {
            return self.config.poll_interval;
        }
        let extra = fastrand::u64(0..=jitter_ms);
        self.config.poll_interval + Duration::from_millis(extra)
    }
}
