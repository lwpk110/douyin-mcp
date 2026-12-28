//! Built-in Xiaohongshu (小红书) `PlatformPlugin` implementation.
//!
//! Execution model:
//! - L2 Network Protocol layer first (cookie/header session requests via injectable [`XhsProtocolTransport`]).
//! - L3 CDP DOM fallback (via injectable [`XhsDomDriver`]) for multi-image/video upload,
//!   title/body/hashtag filling, and publish/draft/scheduled controls.
//! - Risk control, slider captcha, or SMS verification ALWAYS pauses the task into
//!   [`PublishTaskStatus::NeedsIntervention`] and NEVER attempts bypass or automatic fallback.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use content_mcp_core::{
    ensure_private_dir, AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest,
    ContentPublishResult, CoreError, CoreResult, ExecutionTier, MediaCache, PlatformDescriptor,
    PlatformPlugin, PluginKind, PublishMode, PublishTaskStatus, ToolDescriptor,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const XIAOHONGSHU_PLATFORM_ID: &str = "xiaohongshu";
pub const XIAOHONGSHU_ALIASES: &[&str] = &["xhs"];
pub const XHS_CREATOR_HOME_URL: &str = "https://creator.xiaohongshu.com";
pub const XHS_CREATOR_PUBLISH_URL: &str = "https://creator.xiaohongshu.com/publish/publish";

/// Session cookies/headers captured from an authenticated `creator.xiaohongshu.com` browser profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XhsSession {
    pub account_id: String,
    pub cookie_header: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl XhsSession {
    /// Detect whether captured cookie string contains typical Xiaohongshu authenticated tokens.
    pub fn is_authenticated_cookie(cookie: &str) -> bool {
        let lower = cookie.to_ascii_lowercase();
        lower.contains("web_session=")
            || lower.contains("customer-sso-sid=")
            || lower.contains("x-user-id-creator.xiaohongshu.com=")
    }
}

/// Normalized Xiaohongshu note payload dispatched to L2 or L3 transports.
#[derive(Debug, Clone)]
pub struct XhsNotePayload {
    pub account_id: String,
    pub kind: ContentKind,
    pub title: String,
    pub body: String,
    pub hashtags: Vec<String>,
    pub media_paths: Vec<PathBuf>,
    pub cover_path: Option<PathBuf>,
    pub mode: PublishMode,
    pub extra: Value,
}

/// Outcome returned by L2 protocol or L3 DOM execution.
#[derive(Debug, Clone)]
pub struct XhsPublishOutcome {
    pub note_id: Option<String>,
    pub note_url: Option<String>,
    pub message: String,
    pub metadata: Value,
}

/// Reason a task entered human intervention (no bypass ever attempted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XhsInterventionKind {
    CaptchaRequired,
    SmsVerification,
    RiskControl,
    LoginRequired,
}

impl XhsInterventionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CaptchaRequired => "captcha_required",
            Self::SmsVerification => "sms_verification",
            Self::RiskControl => "risk_control",
            Self::LoginRequired => "login_required",
        }
    }
}

/// Injectable L2 network protocol transport for Xiaohongshu creator APIs / in-page fetch.
#[async_trait]
pub trait XhsProtocolTransport: Send + Sync {
    /// Verify whether the account has a valid authenticated creator session.
    async fn check_login(&self, account_id: &str) -> CoreResult<bool>;

    /// Upload media asset via creator protocol and return platform asset ID.
    async fn upload_media(
        &self,
        account_id: &str,
        kind: ContentKind,
        path: &Path,
    ) -> CoreResult<String>;

    /// Submit a note (`ImageText` or `Video`) with immediate/draft/scheduled mode.
    async fn submit_note(
        &self,
        payload: &XhsNotePayload,
        uploaded_media_ids: &[String],
    ) -> CoreResult<XhsPublishOutcome>;
}

/// Injectable L3 CDP browser DOM driver for `creator.xiaohongshu.com`.
#[async_trait]
pub trait XhsDomDriver: Send + Sync {
    /// Sniff whether the headed browser profile is logged in to `creator.xiaohongshu.com`.
    async fn check_login(&self, account_id: &str, profile_dir: &Path) -> CoreResult<bool>;

    /// Execute the full L3 DOM publish flow (upload media, fill title/body/tags, select mode, submit).
    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &XhsNotePayload,
    ) -> CoreResult<XhsPublishOutcome>;
}

/// Default L2 protocol transport that returns `TierUnavailable` until a session transport is configured.
#[derive(Debug, Default)]
pub struct UnavailableXhsProtocolTransport;

#[async_trait]
impl XhsProtocolTransport for UnavailableXhsProtocolTransport {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(false)
    }

    async fn upload_media(
        &self,
        _account_id: &str,
        _kind: ContentKind,
        _path: &Path,
    ) -> CoreResult<String> {
        Err(CoreError::TierUnavailable(
            "Xiaohongshu L2 protocol transport is not configured; falling back to L3 DOM"
                .to_string(),
        ))
    }

    async fn submit_note(
        &self,
        _payload: &XhsNotePayload,
        _uploaded_media_ids: &[String],
    ) -> CoreResult<XhsPublishOutcome> {
        Err(CoreError::TierUnavailable(
            "Xiaohongshu L2 protocol transport is not configured; falling back to L3 DOM"
                .to_string(),
        ))
    }
}

/// Default L3 DOM driver stub used when no live CDP browser is attached.
#[derive(Debug, Default)]
pub struct StubXhsDomDriver;

#[async_trait]
impl XhsDomDriver for StubXhsDomDriver {
    async fn check_login(&self, _account_id: &str, profile_dir: &Path) -> CoreResult<bool> {
        Ok(profile_dir.join("session.json").exists())
    }

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &XhsNotePayload,
    ) -> CoreResult<XhsPublishOutcome> {
        if !profile_dir.join("session.json").exists() {
            return Err(CoreError::InterventionRequired(format!(
                "Xiaohongshu login required for account '{}'; complete QR scan at {}",
                payload.account_id, XHS_CREATOR_HOME_URL
            )));
        }
        Err(CoreError::TierUnavailable(
            "Xiaohongshu L3 live CDP browser driver not attached in this runtime".to_string(),
        ))
    }
}

#[derive(Debug, Clone)]
struct TrackedTask {
    tier: ExecutionTier,
    payload: XhsNotePayload,
    status: PublishTaskStatus,
    intervention: Option<XhsInterventionKind>,
    last_message: Option<String>,
}

/// Built-in Xiaohongshu platform plugin (`xiaohongshu`, alias `xhs`).
pub struct XiaohongshuPlugin {
    profiles_root: PathBuf,
    media_cache: Arc<MediaCache>,
    l2_transport: Arc<dyn XhsProtocolTransport>,
    l3_driver: Arc<dyn XhsDomDriver>,
    auth_sessions: Arc<Mutex<HashMap<String, AuthSessionInfo>>>,
    tasks: Arc<Mutex<HashMap<String, TrackedTask>>>,
}

impl XiaohongshuPlugin {
    /// Construct a production-ready plugin using default transports.
    pub fn with_default_drivers(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
    ) -> CoreResult<Self> {
        Self::new(
            data_dir,
            media_cache,
            Arc::new(UnavailableXhsProtocolTransport),
            Arc::new(StubXhsDomDriver),
        )
    }

    /// Construct a plugin with injectable L2 protocol transport and L3 DOM driver.
    pub fn new(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
        l2_transport: Arc<dyn XhsProtocolTransport>,
        l3_driver: Arc<dyn XhsDomDriver>,
    ) -> CoreResult<Self> {
        let profiles_root = data_dir.join("profiles").join(XIAOHONGSHU_PLATFORM_ID);
        ensure_private_dir(&profiles_root)?;
        Ok(Self {
            profiles_root,
            media_cache,
            l2_transport,
            l3_driver,
            auth_sessions: Arc::new(Mutex::new(HashMap::new())),
            tasks: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Ensure an isolated `0700` profile directory for the given account.
    pub fn ensure_account_profile(&self, account_id: &str) -> CoreResult<PathBuf> {
        let safe = sanitize_account_id(account_id)?;
        let dir = self.profiles_root.join(safe);
        ensure_private_dir(&dir)?;
        Ok(dir)
    }

    fn classify_intervention(msg: &str) -> XhsInterventionKind {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("captcha") || lower.contains("滑块") || lower.contains("验证") {
            if lower.contains("sms") || lower.contains("短信") {
                XhsInterventionKind::SmsVerification
            } else {
                XhsInterventionKind::CaptchaRequired
            }
        } else if lower.contains("login") || lower.contains("扫码") || lower.contains("登录") {
            XhsInterventionKind::LoginRequired
        } else {
            XhsInterventionKind::RiskControl
        }
    }

    async fn build_payload(&self, request: &ContentPublishRequest) -> CoreResult<XhsNotePayload> {
        match request.kind {
            ContentKind::ImageText | ContentKind::Video => {}
            other => {
                return Err(CoreError::Unsupported(format!(
                    "Xiaohongshu supports 'image_text' and 'video' only (got '{}')",
                    other.as_str()
                )));
            }
        }
        if request.media.is_empty() {
            return Err(CoreError::InvalidArgument(
                "Xiaohongshu publish requires at least one media item".to_string(),
            ));
        }

        let mut media_paths = Vec::with_capacity(request.media.len());
        for m in &request.media {
            let resolved = self.media_cache.resolve(m).await?;
            media_paths.push(resolved.path);
        }
        let cover_path = if let Some(cover) = request
            .cover_vertical
            .as_ref()
            .or(request.cover_horizontal.as_ref())
        {
            Some(self.media_cache.resolve(cover).await?.path)
        } else {
            None
        };

        Ok(XhsNotePayload {
            account_id: request.account_id.clone(),
            kind: request.kind,
            title: request.title.clone(),
            body: request.description.clone(),
            hashtags: request.hashtags.clone(),
            media_paths,
            cover_path,
            mode: request.mode.clone(),
            extra: request.extra.clone(),
        })
    }

    fn record_task(&self, task_id: &str, task: TrackedTask) {
        if let Ok(mut guard) = self.tasks.lock() {
            guard.insert(task_id.to_string(), task);
        }
    }

    fn to_intervention_result(
        task_id: &str,
        tier: ExecutionTier,
        kind: XhsInterventionKind,
        message: String,
    ) -> ContentPublishResult {
        ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::NeedsIntervention,
            execution_tier: Some(tier),
            remote_item_id: None,
            remote_url: None,
            message: Some(message),
            metadata: json!({
                "platform": XIAOHONGSHU_PLATFORM_ID,
                "intervention_reason": kind.as_str(),
                "manual_action_url": XHS_CREATOR_PUBLISH_URL,
                "bypass_attempted": false,
            }),
        }
    }

    fn to_success_result(
        task_id: &str,
        tier: ExecutionTier,
        outcome: XhsPublishOutcome,
    ) -> ContentPublishResult {
        ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Succeeded,
            execution_tier: Some(tier),
            remote_item_id: outcome.note_id,
            remote_url: outcome.note_url,
            message: Some(outcome.message),
            metadata: outcome.metadata,
        }
    }
}

#[async_trait]
impl PlatformPlugin for XiaohongshuPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: XIAOHONGSHU_PLATFORM_ID.to_string(),
            display_name: "Xiaohongshu (小红书)".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![ContentKind::ImageText, ContentKind::Video],
            supported_tiers: vec![
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: true,
            supports_schedule: true,
            tools: vec![ToolDescriptor {
                name: "xiaohongshu_plugin_capabilities".to_string(),
                platform: XIAOHONGSHU_PLATFORM_ID.to_string(),
                description:
                    "Return Xiaohongshu plugin capability matrix, aliases, and auth endpoints."
                        .to_string(),
                input_schema: json!({"type": "object", "properties": {}}),
                read_only: true,
                min_tier: ExecutionTier::L2NetworkProtocol,
            }],
        }
    }

    async fn start_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        node_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let profile_dir = self.ensure_account_profile(account_id)?;
        let already_logged_in = self
            .l2_transport
            .check_login(account_id)
            .await
            .unwrap_or(false)
            || self
                .l3_driver
                .check_login(account_id, &profile_dir)
                .await
                .unwrap_or(false);

        let now = Utc::now();
        let status = if already_logged_in {
            AuthSessionStatus::Authenticated
        } else {
            AuthSessionStatus::AwaitingUserAction
        };
        let message = if already_logged_in {
            format!(
                "Xiaohongshu account '{account_id}' is already authenticated on node '{node_id}'."
            )
        } else {
            format!(
                "Profile initialized (0700) for '{account_id}'. Scan QR code at {XHS_CREATOR_HOME_URL} on node '{node_id}'."
            )
        };

        let session = AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: XIAOHONGSHU_PLATFORM_ID.to_string(),
            node_id: node_id.to_string(),
            status,
            qr_image_base64: None,
            novnc_url: None,
            message: Some(message),
            created_at: now,
            updated_at: now,
        };
        if let Ok(mut guard) = self.auth_sessions.lock() {
            guard.insert(auth_session_id.to_string(), session.clone());
        }
        Ok(session)
    }

    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo> {
        let mut session = self
            .auth_sessions
            .lock()
            .ok()
            .and_then(|g| g.get(auth_session_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "xiaohongshu auth_session_id '{auth_session_id}' not found"
                ))
            })?;

        if session.status == AuthSessionStatus::AwaitingUserAction {
            let profile_dir = self.ensure_account_profile(&session.account_id)?;
            let logged_in = self
                .l2_transport
                .check_login(&session.account_id)
                .await
                .unwrap_or(false)
                || self
                    .l3_driver
                    .check_login(&session.account_id, &profile_dir)
                    .await
                    .unwrap_or(false);
            if logged_in {
                session.status = AuthSessionStatus::Authenticated;
                session.updated_at = Utc::now();
                session.message = Some("Xiaohongshu login detected and session verified.".into());
                if let Ok(mut guard) = self.auth_sessions.lock() {
                    guard.insert(auth_session_id.to_string(), session.clone());
                }
            }
        }
        Ok(session)
    }

    async fn publish(
        &self,
        task_id: &str,
        tier: ExecutionTier,
        request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        let payload = self.build_payload(request).await?;
        let profile_dir = self.ensure_account_profile(&request.account_id)?;

        match tier {
            ExecutionTier::L1Official => Err(CoreError::Unsupported(
                "Xiaohongshu does not expose an L1 official publish API; use L2/L3".to_string(),
            )),
            ExecutionTier::L2NetworkProtocol => {
                let mut uploaded_ids = Vec::with_capacity(payload.media_paths.len());
                for media_path in &payload.media_paths {
                    match self
                        .l2_transport
                        .upload_media(&payload.account_id, payload.kind, media_path)
                        .await
                    {
                        Ok(id) => uploaded_ids.push(id),
                        Err(CoreError::InterventionRequired(msg)) => {
                            let kind = Self::classify_intervention(&msg);
                            self.record_task(
                                task_id,
                                TrackedTask {
                                    tier,
                                    payload,
                                    status: PublishTaskStatus::NeedsIntervention,
                                    intervention: Some(kind),
                                    last_message: Some(msg.clone()),
                                },
                            );
                            return Ok(Self::to_intervention_result(task_id, tier, kind, msg));
                        }
                        Err(e) => return Err(e),
                    }
                }

                match self.l2_transport.submit_note(&payload, &uploaded_ids).await {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::Succeeded,
                                intervention: None,
                                last_message: Some(outcome.message.clone()),
                            },
                        );
                        Ok(Self::to_success_result(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        let kind = Self::classify_intervention(&msg);
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                                intervention: Some(kind),
                                last_message: Some(msg.clone()),
                            },
                        );
                        Ok(Self::to_intervention_result(task_id, tier, kind, msg))
                    }
                    Err(e) => Err(e),
                }
            }
            ExecutionTier::L3BrowserDom => {
                match self.l3_driver.publish_via_dom(&profile_dir, &payload).await {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::Succeeded,
                                intervention: None,
                                last_message: Some(outcome.message.clone()),
                            },
                        );
                        Ok(Self::to_success_result(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        let kind = Self::classify_intervention(&msg);
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                                intervention: Some(kind),
                                last_message: Some(msg.clone()),
                            },
                        );
                        Ok(Self::to_intervention_result(task_id, tier, kind, msg))
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    async fn resume_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let task = self
            .tasks
            .lock()
            .ok()
            .and_then(|g| g.get(task_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!("no Xiaohongshu task mapped to '{task_id}'"))
            })?;

        if task.status != PublishTaskStatus::NeedsIntervention {
            return Err(CoreError::Conflict(format!(
                "task '{task_id}' is not paused in needs_intervention (status={:?})",
                task.status
            )));
        }

        let profile_dir = self.ensure_account_profile(&task.payload.account_id)?;
        let res = match task.tier {
            ExecutionTier::L2NetworkProtocol => {
                let mut uploaded_ids = Vec::with_capacity(task.payload.media_paths.len());
                for media_path in &task.payload.media_paths {
                    match self
                        .l2_transport
                        .upload_media(&task.payload.account_id, task.payload.kind, media_path)
                        .await
                    {
                        Ok(id) => uploaded_ids.push(id),
                        Err(CoreError::InterventionRequired(msg)) => {
                            let kind = Self::classify_intervention(&msg);
                            return Ok(Self::to_intervention_result(task_id, task.tier, kind, msg));
                        }
                        Err(e) => return Err(e),
                    }
                }
                self.l2_transport
                    .submit_note(&task.payload, &uploaded_ids)
                    .await
            }
            _ => {
                self.l3_driver
                    .publish_via_dom(&profile_dir, &task.payload)
                    .await
            }
        };

        match res {
            Ok(outcome) => {
                if let Ok(mut guard) = self.tasks.lock() {
                    if let Some(entry) = guard.get_mut(task_id) {
                        entry.status = PublishTaskStatus::Succeeded;
                        entry.intervention = None;
                        entry.last_message = Some(outcome.message.clone());
                    }
                }
                Ok(Self::to_success_result(task_id, task.tier, outcome))
            }
            Err(CoreError::InterventionRequired(msg)) => {
                let kind = Self::classify_intervention(&msg);
                Ok(Self::to_intervention_result(task_id, task.tier, kind, msg))
            }
            Err(e) => Err(e),
        }
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let mut guard = self
            .tasks
            .lock()
            .map_err(|_| CoreError::Internal("xiaohongshu tasks lock poisoned".into()))?;
        let Some(entry) = guard.get_mut(task_id) else {
            return Err(CoreError::NotFound(format!(
                "no Xiaohongshu task mapped to '{task_id}'"
            )));
        };
        if entry.status.is_terminal() {
            return Err(CoreError::Conflict(format!(
                "task '{task_id}' already in terminal status {:?}",
                entry.status
            )));
        }
        entry.status = PublishTaskStatus::Cancelled;
        entry.last_message = Some("task cancelled before publish completion".into());
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Cancelled,
            execution_tier: Some(entry.tier),
            remote_item_id: None,
            remote_url: None,
            message: entry.last_message.clone(),
            metadata: json!({ "platform": XIAOHONGSHU_PLATFORM_ID }),
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, _args: Value) -> CoreResult<Value> {
        match tool_name {
            "xiaohongshu_plugin_capabilities" => Ok(json!({
                "platform": XIAOHONGSHU_PLATFORM_ID,
                "aliases": XIAOHONGSHU_ALIASES,
                "supported_kinds": ["image_text", "video"],
                "supported_modes": ["publish_now", "draft", "scheduled"],
                "supported_tiers": ["l2_network_protocol", "l3_browser_dom"],
                "auth_url": XHS_CREATOR_HOME_URL,
                "publish_url": XHS_CREATOR_PUBLISH_URL,
            })),
            other => Err(CoreError::NotFound(format!(
                "unknown xiaohongshu custom tool '{other}'"
            ))),
        }
    }
}

fn sanitize_account_id(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "account_id cannot be empty".to_string(),
        ));
    }
    let safe: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if safe.is_empty() {
        return Err(CoreError::InvalidArgument(format!(
            "account_id '{raw}' contains no valid filename characters"
        )));
    }
    Ok(safe)
}
