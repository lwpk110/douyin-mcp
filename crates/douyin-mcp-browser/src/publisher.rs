use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::auth::{AuthSniffConfig, AuthSniffer, AuthState};
use crate::diagnostics::{capture_diagnostic_bundle, DiagnosticBundle, StepTraceEntry};
use crate::driver::BrowserDriver;
use crate::error::{BrowserError, BrowserResult};
use crate::human::{HumanInteractor, HumanPacingConfig};
use crate::profile::{AccountId, AccountLockGuard, ProfileManager};
use crate::selectors::{ResolvedElement, SelectorCandidate, SelectorRuleset};

/// Allowed video file extensions for Douyin Creator Center upload.
pub const ALLOWED_VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "webm"];

/// Maximum allowed character length for a video title.
pub const MAX_TITLE_CHARS: usize = 100;

/// Maximum allowed number of hashtags per publish request.
pub const MAX_HASHTAGS: usize = 20;

/// Visibility setting for a published video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PublishVisibility {
    #[default]
    Public,
    Friends,
    Private,
}

/// Structured publish request provided by an upstream LLM / MCP client or CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishRequest {
    pub account_id: AccountId,
    pub video_path: PathBuf,
    pub title: String,
    pub caption: String,
    #[serde(default)]
    pub hashtags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<PublishVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

impl PublishRequest {
    /// Validate local video file existence/extension and title/hashtag sanity
    /// BEFORE acquiring locks or touching any browser session.
    pub fn validate(&self) -> BrowserResult<()> {
        if !self.video_path.exists() {
            return Err(BrowserError::InvalidInput(format!(
                "video file does not exist: '{}'",
                self.video_path.display()
            )));
        }
        if !self.video_path.is_file() {
            return Err(BrowserError::InvalidInput(format!(
                "video path is not a regular file: '{}'",
                self.video_path.display()
            )));
        }
        let metadata = std::fs::metadata(&self.video_path).map_err(|e| {
            BrowserError::InvalidInput(format!(
                "failed to stat video file '{}': {e}",
                self.video_path.display()
            ))
        })?;
        if metadata.len() == 0 {
            return Err(BrowserError::InvalidInput(format!(
                "video file is empty: '{}'",
                self.video_path.display()
            )));
        }

        let ext = self
            .video_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !ALLOWED_VIDEO_EXTENSIONS.contains(&ext.as_str()) {
            return Err(BrowserError::InvalidInput(format!(
                "unsupported video extension '.{ext}'; allowed extensions: {}",
                ALLOWED_VIDEO_EXTENSIONS.join(", ")
            )));
        }

        let title = self.title.trim();
        if title.is_empty() {
            return Err(BrowserError::InvalidInput(
                "title must not be empty".to_string(),
            ));
        }
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(BrowserError::InvalidInput(format!(
                "title exceeds maximum length of {MAX_TITLE_CHARS} characters"
            )));
        }
        if title.contains('\n') || title.contains('\r') {
            return Err(BrowserError::InvalidInput(
                "title must not contain newline characters".to_string(),
            ));
        }

        if self.hashtags.len() > MAX_HASHTAGS {
            return Err(BrowserError::InvalidInput(format!(
                "too many hashtags ({}); maximum allowed is {MAX_HASHTAGS}",
                self.hashtags.len()
            )));
        }
        for raw_tag in &self.hashtags {
            let clean = raw_tag.trim().trim_start_matches('#').trim();
            if clean.is_empty() {
                return Err(BrowserError::InvalidInput(
                    "hashtags must not contain empty entries".to_string(),
                ));
            }
            if clean.chars().any(char::is_whitespace) {
                return Err(BrowserError::InvalidInput(format!(
                    "hashtag '{raw_tag}' must not contain whitespace"
                )));
            }
        }

        Ok(())
    }

    /// Return normalized hashtags without leading `#`.
    pub fn normalized_hashtags(&self) -> Vec<String> {
        self.hashtags
            .iter()
            .map(|t| t.trim().trim_start_matches('#').trim().to_string())
            .filter(|t| !t.is_empty())
            .collect()
    }
}

/// Execution stages emitted via [`PublishProgressEvent`] for Phase 3 state
/// persistence and MCP progress notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishStage {
    Validating,
    AwaitingAuth,
    DismissingDraft,
    Uploading,
    Editing,
    Checking,
    RemediatingCover,
    Publishing,
    Verifying,
    Completed,
}

impl PublishStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validating => "validating",
            Self::AwaitingAuth => "awaiting_auth",
            Self::DismissingDraft => "dismissing_draft",
            Self::Uploading => "uploading",
            Self::Editing => "editing",
            Self::Checking => "checking",
            Self::RemediatingCover => "remediating_cover",
            Self::Publishing => "publishing",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
        }
    }
}

/// Structured progress event emitted during full-chain publish execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishProgressEvent {
    pub run_id: String,
    pub stage: PublishStage,
    pub message: String,
    pub timestamp: String,
}

/// Final outcome of a [`PublishExecutor::execute`] run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PublishOutcome {
    Published {
        manage_url: String,
        verified_via_manage_page: bool,
    },
    NeedsIntervention {
        stage: PublishStage,
        reason: String,
    },
    Failed {
        stage: PublishStage,
        reason: String,
    },
}

/// Complete result of a publish attempt, including structured trace and optional
/// diagnostic bundle (populated on `NeedsIntervention` or `Failed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishResult {
    pub run_id: String,
    pub account_id: AccountId,
    pub idempotency_key: Option<String>,
    pub outcome: PublishOutcome,
    pub trace: Vec<StepTraceEntry>,
    pub diagnostics: Option<DiagnosticBundle>,
}

/// Configuration for [`PublishExecutor`].
#[derive(Debug, Clone)]
pub struct PublisherConfig {
    pub pacing: HumanPacingConfig,
    pub auth: AuthSniffConfig,
    pub selectors: SelectorRuleset,
    pub editor_ready_timeout: Duration,
    pub assistant_check_timeout: Duration,
    pub post_publish_verify_timeout: Duration,
    pub poll_interval: Duration,
    pub max_cover_remediation_attempts: usize,
}

impl Default for PublisherConfig {
    fn default() -> Self {
        Self {
            pacing: HumanPacingConfig::default(),
            auth: AuthSniffConfig::default(),
            selectors: SelectorRuleset::default_v1(),
            editor_ready_timeout: Duration::from_secs(120),
            assistant_check_timeout: Duration::from_secs(30),
            post_publish_verify_timeout: Duration::from_secs(20),
            poll_interval: Duration::from_millis(500),
            max_cover_remediation_attempts: 2,
        }
    }
}

impl PublisherConfig {
    /// Fast, zero-delay configuration for offline unit/integration tests.
    pub fn deterministic_fast() -> Self {
        Self {
            pacing: HumanPacingConfig::deterministic_fast(),
            auth: AuthSniffConfig {
                poll_interval: Duration::from_millis(5),
                jitter: Duration::ZERO,
                timeout: Duration::from_millis(250),
                ..AuthSniffConfig::default()
            },
            selectors: SelectorRuleset::default_v1(),
            editor_ready_timeout: Duration::from_millis(200),
            assistant_check_timeout: Duration::from_millis(200),
            post_publish_verify_timeout: Duration::from_millis(80),
            poll_interval: Duration::from_millis(5),
            max_cover_remediation_attempts: 2,
        }
    }
}

/// Deterministic, human-paced full-chain video publish executor for
/// `creator.douyin.com` (ADR-0001 Phase 2).
#[derive(Debug, Clone)]
pub struct PublishExecutor {
    config: PublisherConfig,
    profile_manager: ProfileManager,
}

impl PublishExecutor {
    pub fn new(config: PublisherConfig, profile_manager: ProfileManager) -> Self {
        Self {
            config,
            profile_manager,
        }
    }

    pub fn config(&self) -> &PublisherConfig {
        &self.config
    }

    pub fn profile_manager(&self) -> &ProfileManager {
        &self.profile_manager
    }

    /// Execute the full publish chain under the per-account serial lock.
    ///
    /// `on_progress` receives structured [`PublishProgressEvent`] updates as the
    /// executor advances through stages, enabling Phase 3 to wire persisted state
    /// transitions and MCP progress notifications directly.
    pub async fn execute<F>(
        &self,
        driver: &dyn BrowserDriver,
        request: &PublishRequest,
        on_progress: F,
    ) -> BrowserResult<PublishResult>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        // Step 0: Validate input BEFORE acquiring lock or touching browser.
        request.validate()?;

        // Acquire per-account serial execution lock (in-process + OS file lock).
        let account_lock = self
            .profile_manager
            .acquire_lock(&request.account_id)
            .await?;

        self.execute_holding_lock(&account_lock, driver, request, on_progress)
            .await
    }

    /// Execute the full publish chain when the caller already holds the
    /// per-account [`AccountLockGuard`] (used by [`crate::PublishJobManager`]
    /// so browser launch, execution, and shutdown share a single lock).
    pub(crate) async fn execute_holding_lock<F>(
        &self,
        _account_lock: &AccountLockGuard,
        driver: &dyn BrowserDriver,
        request: &PublishRequest,
        mut on_progress: F,
    ) -> BrowserResult<PublishResult>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        request.validate()?;

        let run_id = Uuid::new_v4().to_string();
        let mut trace = Vec::new();
        let interactor = HumanInteractor::new(self.config.pacing.clone());

        emit_progress(
            &run_id,
            PublishStage::Validating,
            "validated publish request",
            &mut trace,
            &mut on_progress,
        );

        // Step 1: Ensure authenticated via Phase 1 AuthSniffer.
        emit_progress(
            &run_id,
            PublishStage::AwaitingAuth,
            "checking Douyin Creator Center login state",
            &mut trace,
            &mut on_progress,
        );
        let sniffer = AuthSniffer::new(self.config.auth.clone());
        let mut auth_events = Vec::new();
        match sniffer
            .wait_for_auth(driver, |state| auth_events.push(state.clone()))
            .await
        {
            Ok(AuthState::Authenticated) => {
                trace.push(StepTraceEntry::new(
                    PublishStage::AwaitingAuth.as_str(),
                    "auth_sniff",
                    "ok",
                    "Creator Center session authenticated",
                ));
            }
            Ok(AuthState::NeedsIntervention { reason }) => {
                return self
                    .finish_intervention(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::AwaitingAuth,
                        reason,
                        trace,
                    )
                    .await;
            }
            Ok(AuthState::AwaitingAuth { reason }) => {
                return self
                    .finish_intervention(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::AwaitingAuth,
                        reason,
                        trace,
                    )
                    .await;
            }
            Err(BrowserError::AuthTimeout { timeout_secs }) => {
                return self
                    .finish_intervention(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::AwaitingAuth,
                        format!("authentication timed out after {timeout_secs}s"),
                        trace,
                    )
                    .await;
            }
            Err(err) => {
                return self
                    .finish_failed(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::AwaitingAuth,
                        err.to_string(),
                        trace,
                    )
                    .await;
            }
        }

        // Step 2: Detect and dismiss stale unpublished draft prompt if present.
        if let Some(reason) = self.check_risk_control(driver).await? {
            return self
                .finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::DismissingDraft,
                    reason,
                    trace,
                )
                .await;
        }
        if let Err(err) = self
            .dismiss_stale_draft_if_present(
                &run_id,
                driver,
                &interactor,
                &mut trace,
                &mut on_progress,
            )
            .await
        {
            return self
                .finish_failed(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::DismissingDraft,
                    err.to_string(),
                    trace,
                )
                .await;
        }

        // Step 3: Upload local video file and wait for editor readiness.
        emit_progress(
            &run_id,
            PublishStage::Uploading,
            "uploading local video file",
            &mut trace,
            &mut on_progress,
        );
        if let Some(reason) = self.check_risk_control(driver).await? {
            return self
                .finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Uploading,
                    reason,
                    trace,
                )
                .await;
        }
        let upload_el = match self
            .resolve_required(
                driver,
                &self.config.selectors.upload_file_input,
                "upload_file_input",
            )
            .await
        {
            Ok(el) => el,
            Err(err) => {
                return self
                    .finish_failed(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::Uploading,
                        err.to_string(),
                        trace,
                    )
                    .await;
            }
        };
        if let Err(err) = driver
            .upload_files(&upload_el.handle, std::slice::from_ref(&request.video_path))
            .await
        {
            return self
                .finish_failed(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Uploading,
                    format!("video upload failed: {err}"),
                    trace,
                )
                .await;
        }
        trace.push(StepTraceEntry::new(
            PublishStage::Uploading.as_str(),
            "upload_files",
            "ok",
            format!("attached video via {}", upload_el.candidate.describe()),
        ));

        match self.wait_for_editor_ready(driver).await? {
            EditorReadyStatus::Ready => {
                trace.push(StepTraceEntry::new(
                    PublishStage::Uploading.as_str(),
                    "wait_editor_ready",
                    "ok",
                    "publish editor form is ready",
                ));
            }
            EditorReadyStatus::RiskControl(reason) => {
                return self
                    .finish_intervention(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::Uploading,
                        reason,
                        trace,
                    )
                    .await;
            }
            EditorReadyStatus::TimedOut => {
                return self
                    .finish_intervention(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::Uploading,
                        "timed out waiting for publish editor form after video upload".to_string(),
                        trace,
                    )
                    .await;
            }
        }

        // Step 4: Human-paced fill of title, caption, and #hashtags.
        emit_progress(
            &run_id,
            PublishStage::Editing,
            "filling title, caption, and hashtags with human-like cadence",
            &mut trace,
            &mut on_progress,
        );
        if let Some(reason) = self.check_risk_control(driver).await? {
            return self
                .finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Editing,
                    reason,
                    trace,
                )
                .await;
        }
        if let Err(err) = self
            .fill_metadata(driver, &interactor, request, &mut trace)
            .await
        {
            return self
                .finish_failed(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Editing,
                    err.to_string(),
                    trace,
                )
                .await;
        }

        // Step 5: Inspect 「发文助手」 panel & remediate 「横/竖双封面缺失」 if needed.
        emit_progress(
            &run_id,
            PublishStage::Checking,
            "inspecting Publish Assistant (发文助手) checks",
            &mut trace,
            &mut on_progress,
        );
        match self
            .inspect_and_remediate_assistant(
                &run_id,
                driver,
                &interactor,
                &mut trace,
                &mut on_progress,
            )
            .await?
        {
            AssistantCheckStatus::Passed => {
                trace.push(StepTraceEntry::new(
                    PublishStage::Checking.as_str(),
                    "assistant_passed",
                    "ok",
                    "Publish Assistant verified: 作品未见异常 & 封面检测通过",
                ));
            }
            AssistantCheckStatus::NeedsIntervention { stage, reason } => {
                return self
                    .finish_intervention(&run_id, request, Some(driver), stage, reason, trace)
                    .await;
            }
            AssistantCheckStatus::Failed { stage, reason } => {
                return self
                    .finish_failed(&run_id, request, Some(driver), stage, reason, trace)
                    .await;
            }
        }

        // Step 6: Automatically click 「发布」 ONCE (no mandatory second HITL gate per ADR-0001).
        emit_progress(
            &run_id,
            PublishStage::Publishing,
            "clicking Publish (发布)",
            &mut trace,
            &mut on_progress,
        );
        if let Some(reason) = self.check_risk_control(driver).await? {
            return self
                .finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Publishing,
                    reason,
                    trace,
                )
                .await;
        }
        let publish_el = match self
            .resolve_required(
                driver,
                &self.config.selectors.publish_button,
                "publish_button",
            )
            .await
        {
            Ok(el) => el,
            Err(err) => {
                return self
                    .finish_failed(
                        &run_id,
                        request,
                        Some(driver),
                        PublishStage::Publishing,
                        err.to_string(),
                        trace,
                    )
                    .await;
            }
        };

        interactor.pause_between_actions().await;
        if let Err(err) = interactor
            .click_selector_human(driver, &publish_el.handle)
            .await
        {
            return self
                .finish_failed(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Publishing,
                    format!("failed to click publish button: {err}"),
                    trace,
                )
                .await;
        }
        trace.push(StepTraceEntry::new(
            PublishStage::Publishing.as_str(),
            "click_publish",
            "ok",
            format!("clicked publish via {}", publish_el.candidate.describe()),
        ));

        // Step 7: Verify submission with Anti-Duplicate Publish Guarantee.
        // NEVER auto-retry clicking 「发布」 after this point!
        emit_progress(
            &run_id,
            PublishStage::Verifying,
            "verifying publication redirect to /creator-micro/content/manage",
            &mut trace,
            &mut on_progress,
        );
        match self.verify_submission(driver, request, &mut trace).await? {
            VerificationStatus::Published {
                manage_url,
                verified_via_manage_page,
            } => {
                emit_progress(
                    &run_id,
                    PublishStage::Completed,
                    "video published and verified",
                    &mut trace,
                    &mut on_progress,
                );
                info!(
                    run_id = %run_id,
                    account_id = %request.account_id,
                    manage_url = %manage_url,
                    verified_via_manage_page,
                    "publish completed successfully"
                );
                Ok(PublishResult {
                    run_id,
                    account_id: request.account_id.clone(),
                    idempotency_key: request.idempotency_key.clone(),
                    outcome: PublishOutcome::Published {
                        manage_url,
                        verified_via_manage_page,
                    },
                    trace,
                    diagnostics: None,
                })
            }
            VerificationStatus::NeedsIntervention(reason) => {
                self.finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Verifying,
                    reason,
                    trace,
                )
                .await
            }
        }
    }

    /// Safely verify whether a previously submitted video is already present on
    /// `/creator-micro/content/manage` without ever clicking 「发布」 again.
    ///
    /// Used by Phase 3 `resume_job` when a job entered `needs_intervention` during
    /// `Publishing` or `Verifying` (uncertain post-publish state).
    pub async fn verify_manage_page_only<F>(
        &self,
        driver: &dyn BrowserDriver,
        request: &PublishRequest,
        on_progress: F,
    ) -> BrowserResult<PublishResult>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        let account_lock = self
            .profile_manager
            .acquire_lock(&request.account_id)
            .await?;

        self.verify_manage_page_only_holding_lock(&account_lock, driver, request, on_progress)
            .await
    }

    pub(crate) async fn verify_manage_page_only_holding_lock<F>(
        &self,
        _account_lock: &AccountLockGuard,
        driver: &dyn BrowserDriver,
        request: &PublishRequest,
        mut on_progress: F,
    ) -> BrowserResult<PublishResult>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        let run_id = Uuid::new_v4().to_string();
        let mut trace = Vec::new();

        emit_progress(
            &run_id,
            PublishStage::Verifying,
            "resuming uncertain post-publish state: verifying /creator-micro/content/manage without re-clicking Publish",
            &mut trace,
            &mut on_progress,
        );

        match self.verify_submission(driver, request, &mut trace).await? {
            VerificationStatus::Published {
                manage_url,
                verified_via_manage_page,
            } => {
                emit_progress(
                    &run_id,
                    PublishStage::Completed,
                    "confirmed video published on /creator-micro/content/manage",
                    &mut trace,
                    &mut on_progress,
                );
                Ok(PublishResult {
                    run_id,
                    account_id: request.account_id.clone(),
                    idempotency_key: request.idempotency_key.clone(),
                    outcome: PublishOutcome::Published {
                        manage_url,
                        verified_via_manage_page,
                    },
                    trace,
                    diagnostics: None,
                })
            }
            VerificationStatus::NeedsIntervention(reason) => {
                self.finish_intervention(
                    &run_id,
                    request,
                    Some(driver),
                    PublishStage::Verifying,
                    reason,
                    trace,
                )
                .await
            }
        }
    }

    async fn check_risk_control(
        &self,
        driver: &dyn BrowserDriver,
    ) -> BrowserResult<Option<String>> {
        let url = driver.current_url().await?;
        let text = driver.page_text().await?;
        Ok(self.config.selectors.detect_risk_control(&url, &text))
    }

    async fn resolve_required(
        &self,
        driver: &dyn BrowserDriver,
        candidates: &[SelectorCandidate],
        label: &str,
    ) -> BrowserResult<ResolvedElement> {
        driver
            .find_first_selector(candidates)
            .await?
            .ok_or_else(|| BrowserError::ElementNotFound(label.to_string()))
    }

    async fn dismiss_stale_draft_if_present<F>(
        &self,
        run_id: &str,
        driver: &dyn BrowserDriver,
        interactor: &HumanInteractor,
        trace: &mut Vec<StepTraceEntry>,
        on_progress: &mut F,
    ) -> BrowserResult<()>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        let text = driver.page_text().await?;
        let has_prompt_marker = self
            .config
            .selectors
            .stale_draft_prompt_markers
            .iter()
            .any(|m| text.contains(m.as_str()));

        if !has_prompt_marker {
            return Ok(());
        }

        if let Some(discard_el) = driver
            .find_first_selector(&self.config.selectors.stale_draft_discard_button)
            .await?
        {
            emit_progress(
                run_id,
                PublishStage::DismissingDraft,
                "dismissing stale unpublished draft prompt",
                trace,
                on_progress,
            );
            interactor.pause_between_actions().await;
            interactor
                .click_selector_human(driver, &discard_el.handle)
                .await?;
            interactor.pause_between_actions().await;
            trace.push(StepTraceEntry::new(
                PublishStage::DismissingDraft.as_str(),
                "dismiss_stale_draft",
                "ok",
                format!(
                    "dismissed stale draft via {}",
                    discard_el.candidate.describe()
                ),
            ));
        }
        Ok(())
    }

    async fn wait_for_editor_ready(
        &self,
        driver: &dyn BrowserDriver,
    ) -> BrowserResult<EditorReadyStatus> {
        let deadline = Instant::now() + self.config.editor_ready_timeout;
        loop {
            if let Some(reason) = self.check_risk_control(driver).await? {
                return Ok(EditorReadyStatus::RiskControl(reason));
            }
            let text = driver.page_text().await?;
            let has_marker = self
                .config
                .selectors
                .editor_ready_markers
                .iter()
                .any(|m| text.contains(m.as_str()));
            let has_title = driver
                .find_first_selector(&self.config.selectors.title_input)
                .await?
                .is_some();

            if has_marker || has_title {
                return Ok(EditorReadyStatus::Ready);
            }

            if Instant::now() >= deadline {
                return Ok(EditorReadyStatus::TimedOut);
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }
    }

    async fn fill_metadata(
        &self,
        driver: &dyn BrowserDriver,
        interactor: &HumanInteractor,
        request: &PublishRequest,
        trace: &mut Vec<StepTraceEntry>,
    ) -> BrowserResult<()> {
        // 1. Title
        let title_el = self
            .resolve_required(driver, &self.config.selectors.title_input, "title_input")
            .await?;
        interactor.pause_between_actions().await;
        interactor
            .clear_and_type_human(driver, &title_el.handle, request.title.trim())
            .await?;
        trace.push(StepTraceEntry::new(
            PublishStage::Editing.as_str(),
            "fill_title",
            "ok",
            format!("filled title via {}", title_el.candidate.describe()),
        ));

        // 2. Caption
        let caption_el = self
            .resolve_required(
                driver,
                &self.config.selectors.caption_editor,
                "caption_editor",
            )
            .await?;
        interactor.pause_between_actions().await;
        interactor
            .clear_and_type_human(driver, &caption_el.handle, request.caption.trim())
            .await?;
        trace.push(StepTraceEntry::new(
            PublishStage::Editing.as_str(),
            "fill_caption",
            "ok",
            format!("filled caption via {}", caption_el.candidate.describe()),
        ));

        // 3. Hashtags (#话题 pill selection)
        let tags = request.normalized_hashtags();
        for (idx, tag) in tags.iter().enumerate() {
            if !request.caption.trim().is_empty() || idx > 0 {
                interactor.type_text_human(driver, " ").await?;
            }
            interactor
                .type_text_human(driver, &format!("#{tag}"))
                .await?;
            interactor.pause_between_actions().await;

            if let Some(option_el) = driver
                .find_first_selector(&self.config.selectors.hashtag_dropdown_item)
                .await?
            {
                interactor
                    .click_selector_human(driver, &option_el.handle)
                    .await?;
                trace.push(StepTraceEntry::new(
                    PublishStage::Editing.as_str(),
                    "select_hashtag_pill",
                    "ok",
                    format!("selected #{tag} via {}", option_el.candidate.describe()),
                ));
            } else {
                driver.press_key("Enter").await?;
                trace.push(StepTraceEntry::new(
                    PublishStage::Editing.as_str(),
                    "confirm_hashtag_enter",
                    "ok",
                    format!("confirmed #{tag} via Enter"),
                ));
            }
        }

        // Ensure any lingering topic suggestion dropdown is dismissed so it never
        // obstructs cover or Publish Assistant buttons.
        if !tags.is_empty()
            && driver
                .find_first_selector(&self.config.selectors.hashtag_dropdown_item)
                .await?
                .is_some()
        {
            driver.press_key("Escape").await?;
        }

        Ok(())
    }

    async fn inspect_and_remediate_assistant<F>(
        &self,
        run_id: &str,
        driver: &dyn BrowserDriver,
        interactor: &HumanInteractor,
        trace: &mut Vec<StepTraceEntry>,
        on_progress: &mut F,
    ) -> BrowserResult<AssistantCheckStatus>
    where
        F: FnMut(PublishProgressEvent) + Send,
    {
        let mut cover_attempts = 0usize;
        let deadline = Instant::now() + self.config.assistant_check_timeout;

        loop {
            if let Some(reason) = self.check_risk_control(driver).await? {
                return Ok(AssistantCheckStatus::NeedsIntervention {
                    stage: PublishStage::Checking,
                    reason,
                });
            }

            let text = driver.page_text().await?;

            // Pass condition: ALL required pass markers must appear (e.g. 作品未见异常 + 封面检测通过).
            let all_passed = !self.config.selectors.assistant_pass_markers.is_empty()
                && self
                    .config
                    .selectors
                    .assistant_pass_markers
                    .iter()
                    .all(|m| text.contains(m.as_str()));
            if all_passed {
                return Ok(AssistantCheckStatus::Passed);
            }

            // Recoverable condition: 「横/竖双封面缺失」 -> remediate dual cover & recheck.
            let missing_dual_cover = self
                .config
                .selectors
                .dual_cover_missing_markers
                .iter()
                .any(|m| text.contains(m.as_str()));

            if missing_dual_cover && cover_attempts < self.config.max_cover_remediation_attempts {
                cover_attempts += 1;
                emit_progress(
                    run_id,
                    PublishStage::RemediatingCover,
                    &format!(
                        "detected missing dual cover (横/竖双封面缺失); remediating (attempt {cover_attempts})"
                    ),
                    trace,
                    on_progress,
                );

                if let Err(err) = self.remediate_dual_cover(driver, interactor, trace).await {
                    return Ok(AssistantCheckStatus::NeedsIntervention {
                        stage: PublishStage::RemediatingCover,
                        reason: format!("dual cover remediation failed: {err}"),
                    });
                }
                continue;
            }

            // Unrecoverable Publish Assistant error -> pause with NeedsIntervention (NEVER bypass).
            if let Some(marker) = self
                .config
                .selectors
                .assistant_unrecoverable_markers
                .iter()
                .find(|m| text.contains(m.as_str()))
            {
                return Ok(AssistantCheckStatus::NeedsIntervention {
                    stage: PublishStage::Checking,
                    reason: format!("Publish Assistant reported unrecoverable issue: {marker}"),
                });
            }

            if Instant::now() >= deadline {
                return Ok(AssistantCheckStatus::NeedsIntervention {
                    stage: PublishStage::Checking,
                    reason: "Publish Assistant did not report both '作品未见异常' and '封面检测通过' before timeout".to_string(),
                });
            }

            tokio::time::sleep(self.config.poll_interval).await;
        }
    }

    async fn remediate_dual_cover(
        &self,
        driver: &dyn BrowserDriver,
        interactor: &HumanInteractor,
        trace: &mut Vec<StepTraceEntry>,
    ) -> BrowserResult<()> {
        let steps: &[(&str, &[SelectorCandidate])] = &[
            ("select_cover", &self.config.selectors.select_cover_button),
            (
                "set_horizontal_cover",
                &self.config.selectors.set_horizontal_cover_button,
            ),
            (
                "set_vertical_cover",
                &self.config.selectors.set_vertical_cover_button,
            ),
            (
                "cover_modal_done",
                &self.config.selectors.cover_modal_done_button,
            ),
            ("recheck_assistant", &self.config.selectors.recheck_button),
        ];

        for (step_name, candidates) in steps {
            if let Some(reason) = self.check_risk_control(driver).await? {
                return Err(BrowserError::NeedsIntervention { reason });
            }
            let el = self.resolve_required(driver, candidates, step_name).await?;
            interactor.pause_between_actions().await;
            interactor.click_selector_human(driver, &el.handle).await?;
            trace.push(StepTraceEntry::new(
                PublishStage::RemediatingCover.as_str(),
                *step_name,
                "ok",
                format!("clicked via {}", el.candidate.describe()),
            ));
        }

        Ok(())
    }

    async fn verify_submission(
        &self,
        driver: &dyn BrowserDriver,
        request: &PublishRequest,
        trace: &mut Vec<StepTraceEntry>,
    ) -> BrowserResult<VerificationStatus> {
        let deadline = Instant::now() + self.config.post_publish_verify_timeout;

        loop {
            let url = driver.current_url().await?;
            let text = driver.page_text().await?;

            if let Some(reason) = self.config.selectors.detect_risk_control(&url, &text) {
                return Ok(VerificationStatus::NeedsIntervention(format!(
                    "risk-control challenge after clicking publish ({reason}); do NOT auto-retry"
                )));
            }

            if url.contains(&self.config.selectors.manage_page_url_marker) {
                trace.push(StepTraceEntry::new(
                    PublishStage::Verifying.as_str(),
                    "redirect_verified",
                    "ok",
                    "redirected to /creator-micro/content/manage",
                ));
                return Ok(VerificationStatus::Published {
                    manage_url: url,
                    verified_via_manage_page: true,
                });
            }

            if text.contains("发布成功") {
                trace.push(StepTraceEntry::new(
                    PublishStage::Verifying.as_str(),
                    "success_marker_verified",
                    "ok",
                    "observed '发布成功' confirmation marker",
                ));
                return Ok(VerificationStatus::Published {
                    manage_url: url,
                    verified_via_manage_page: false,
                });
            }

            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }

        // Anti-Duplicate Publish Guarantee:
        // Post-click confirmation was uncertain/timed out. NEVER click 「发布」 again.
        // Explicitly inspect /creator-micro/content/manage to check if the video is already posted.
        warn!(
            account_id = %request.account_id,
            "post-publish redirect uncertain; inspecting /creator-micro/content/manage without retrying click"
        );
        trace.push(StepTraceEntry::new(
            PublishStage::Verifying.as_str(),
            "inspect_manage_page_fallback",
            "warning",
            "post-publish confirmation uncertain; navigating to /creator-micro/content/manage to check for already-posted video",
        ));

        driver.goto(&self.config.selectors.manage_page_url).await?;
        let manage_url = driver.current_url().await?;
        let manage_text = driver.page_text().await?;

        if let Some(reason) = self
            .config
            .selectors
            .detect_risk_control(&manage_url, &manage_text)
        {
            return Ok(VerificationStatus::NeedsIntervention(format!(
                "risk-control challenge while inspecting manage page ({reason})"
            )));
        }

        let title_probe: String = request.title.trim().chars().take(16).collect();
        if manage_url.contains(&self.config.selectors.manage_page_url_marker)
            && !title_probe.is_empty()
            && manage_text.contains(&title_probe)
        {
            trace.push(StepTraceEntry::new(
                PublishStage::Verifying.as_str(),
                "manage_page_title_found",
                "ok",
                "found published video title on /creator-micro/content/manage",
            ));
            return Ok(VerificationStatus::Published {
                manage_url,
                verified_via_manage_page: true,
            });
        }

        Ok(VerificationStatus::NeedsIntervention(
            "post-publish confirmation uncertain: inspected /creator-micro/content/manage and could not confirm video presence; manual verification required (never auto-retrying Publish)".to_string(),
        ))
    }

    async fn finish_intervention(
        &self,
        run_id: &str,
        request: &PublishRequest,
        driver: Option<&dyn BrowserDriver>,
        stage: PublishStage,
        reason: String,
        mut trace: Vec<StepTraceEntry>,
    ) -> BrowserResult<PublishResult> {
        warn!(
            run_id = %run_id,
            account_id = %request.account_id,
            stage = stage.as_str(),
            reason = %reason,
            "publish paused: human intervention required"
        );
        trace.push(StepTraceEntry::new(
            stage.as_str(),
            "needs_intervention",
            "needs_intervention",
            &reason,
        ));
        let diagnostics = capture_diagnostic_bundle(
            self.profile_manager.data_dir(),
            run_id,
            driver,
            stage.as_str(),
            "needs_intervention",
            &reason,
            &trace,
        )
        .await
        .ok();

        Ok(PublishResult {
            run_id: run_id.to_string(),
            account_id: request.account_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
            outcome: PublishOutcome::NeedsIntervention { stage, reason },
            trace,
            diagnostics,
        })
    }

    async fn finish_failed(
        &self,
        run_id: &str,
        request: &PublishRequest,
        driver: Option<&dyn BrowserDriver>,
        stage: PublishStage,
        reason: String,
        mut trace: Vec<StepTraceEntry>,
    ) -> BrowserResult<PublishResult> {
        warn!(
            run_id = %run_id,
            account_id = %request.account_id,
            stage = stage.as_str(),
            reason = %reason,
            "publish failed"
        );
        trace.push(StepTraceEntry::new(
            stage.as_str(),
            "failed",
            "failed",
            &reason,
        ));
        let diagnostics = capture_diagnostic_bundle(
            self.profile_manager.data_dir(),
            run_id,
            driver,
            stage.as_str(),
            "failed",
            &reason,
            &trace,
        )
        .await
        .ok();

        Ok(PublishResult {
            run_id: run_id.to_string(),
            account_id: request.account_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
            outcome: PublishOutcome::Failed { stage, reason },
            trace,
            diagnostics,
        })
    }
}

enum EditorReadyStatus {
    Ready,
    RiskControl(String),
    TimedOut,
}

enum AssistantCheckStatus {
    Passed,
    NeedsIntervention {
        stage: PublishStage,
        reason: String,
    },
    #[allow(dead_code)]
    Failed {
        stage: PublishStage,
        reason: String,
    },
}

enum VerificationStatus {
    Published {
        manage_url: String,
        verified_via_manage_page: bool,
    },
    NeedsIntervention(String),
}

fn emit_progress<F>(
    run_id: &str,
    stage: PublishStage,
    message: &str,
    trace: &mut Vec<StepTraceEntry>,
    on_progress: &mut F,
) where
    F: FnMut(PublishProgressEvent) + Send,
{
    debug!(
        run_id,
        stage = stage.as_str(),
        message,
        "publish stage progress"
    );
    let event = PublishProgressEvent {
        run_id: run_id.to_string(),
        stage,
        message: message.to_string(),
        timestamp: Utc::now().to_rfc3339(),
    };
    trace.push(StepTraceEntry::new(stage.as_str(), "stage", "ok", message));
    on_progress(event);
}
