use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use content_mcp_core::{
    ensure_private_dir, AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest,
    ContentPublishResult, CoreError, CoreResult, ExecutionTier, MediaCache, PlatformDescriptor,
    PlatformPlugin, PluginKind, PublishMode, PublishTaskStatus, ToolDescriptor,
};
use serde_json::{json, Value};

pub const WECHAT_CHANNELS_PLATFORM_ID: &str = "wechat_channels";
pub const WECHAT_CHANNELS_ALIASES: &[&str] = &["channels", "sph"];
pub const WECHAT_CHANNELS_URL: &str = "https://channels.weixin.qq.com";

/// Normalized WeChat Channels (视频号) payload.
#[derive(Debug, Clone)]
pub struct ChannelsContentPayload {
    pub account_id: String,
    pub kind: ContentKind,
    pub title: String,
    pub description: String,
    pub hashtags: Vec<String>,
    pub media_paths: Vec<PathBuf>,
    pub cover_path: Option<PathBuf>,
    pub mode: PublishMode,
    pub extra: Value,
}

/// Outcome returned by WeChat Channels L2 protocol or L3 DOM execution.
#[derive(Debug, Clone)]
pub struct ChannelsPublishOutcome {
    pub feed_id: Option<String>,
    pub feed_url: Option<String>,
    pub message: String,
    pub metadata: Value,
}

/// Injectable L2 protocol transport for WeChat Channels.
#[async_trait]
pub trait ChannelsProtocolTransport: Send + Sync {
    async fn check_login(&self, account_id: &str) -> CoreResult<bool>;

    async fn publish_feed(
        &self,
        payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome>;
}

/// Injectable L3 CDP DOM driver for `channels.weixin.qq.com`.
#[async_trait]
pub trait ChannelsDomDriver: Send + Sync {
    async fn check_login(&self, account_id: &str, profile_dir: &Path) -> CoreResult<bool>;

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome>;
}

#[derive(Debug, Default)]
pub struct UnavailableChannelsProtocolTransport;

#[async_trait]
impl ChannelsProtocolTransport for UnavailableChannelsProtocolTransport {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(false)
    }

    async fn publish_feed(
        &self,
        _payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        Err(CoreError::TierUnavailable(
            "WeChat Channels L2 protocol transport not configured; falling back to L3 DOM".into(),
        ))
    }
}

#[derive(Debug, Default)]
pub struct StubChannelsDomDriver;

#[async_trait]
impl ChannelsDomDriver for StubChannelsDomDriver {
    async fn check_login(&self, _account_id: &str, profile_dir: &Path) -> CoreResult<bool> {
        Ok(profile_dir.join("session.json").exists())
    }

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        if !profile_dir.join("session.json").exists() {
            return Err(CoreError::InterventionRequired(format!(
                "WeChat Channels login required for '{}'; scan QR code at {}",
                payload.account_id, WECHAT_CHANNELS_URL
            )));
        }
        Err(CoreError::TierUnavailable(
            "WeChat Channels L3 live CDP browser driver not attached".into(),
        ))
    }
}

#[derive(Debug, Clone)]
struct TrackedChannelsTask {
    tier: ExecutionTier,
    payload: ChannelsContentPayload,
    status: PublishTaskStatus,
}

/// Built-in WeChat Channels plugin (`wechat_channels`, aliases `channels` / `sph`).
pub struct WechatChannelsPlugin {
    profiles_root: PathBuf,
    media_cache: Arc<MediaCache>,
    l2_transport: Arc<dyn ChannelsProtocolTransport>,
    l3_driver: Arc<dyn ChannelsDomDriver>,
    auth_sessions: Arc<Mutex<HashMap<String, AuthSessionInfo>>>,
    tasks: Arc<Mutex<HashMap<String, TrackedChannelsTask>>>,
}

impl WechatChannelsPlugin {
    pub fn with_default_drivers(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
    ) -> CoreResult<Self> {
        Self::new(
            data_dir,
            media_cache,
            Arc::new(UnavailableChannelsProtocolTransport),
            Arc::new(StubChannelsDomDriver),
        )
    }

    pub fn new(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
        l2_transport: Arc<dyn ChannelsProtocolTransport>,
        l3_driver: Arc<dyn ChannelsDomDriver>,
    ) -> CoreResult<Self> {
        let profiles_root = data_dir.join("profiles").join(WECHAT_CHANNELS_PLATFORM_ID);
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

    pub fn ensure_account_profile(&self, account_id: &str) -> CoreResult<PathBuf> {
        let safe: String = account_id
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if safe.is_empty() {
            return Err(CoreError::InvalidArgument(
                "account_id cannot be empty".into(),
            ));
        }
        let dir = self.profiles_root.join(safe);
        ensure_private_dir(&dir)?;
        Ok(dir)
    }

    async fn build_payload(
        &self,
        request: &ContentPublishRequest,
    ) -> CoreResult<ChannelsContentPayload> {
        match request.kind {
            ContentKind::Video | ContentKind::ImageText => {}
            other => {
                return Err(CoreError::Unsupported(format!(
                    "WeChat Channels supports 'video' and 'image_text' only (got '{}')",
                    other.as_str()
                )));
            }
        }
        if request.media.is_empty() {
            return Err(CoreError::InvalidArgument(
                "WeChat Channels publish requires at least one media item".into(),
            ));
        }

        let mut media_paths = Vec::with_capacity(request.media.len());
        for m in &request.media {
            media_paths.push(self.media_cache.resolve(m).await?.path);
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

        Ok(ChannelsContentPayload {
            account_id: request.account_id.clone(),
            kind: request.kind,
            title: request.title.clone(),
            description: request.description.clone(),
            hashtags: request.hashtags.clone(),
            media_paths,
            cover_path,
            mode: request.mode.clone(),
            extra: request.extra.clone(),
        })
    }

    fn record_task(&self, task_id: &str, task: TrackedChannelsTask) {
        if let Ok(mut guard) = self.tasks.lock() {
            guard.insert(task_id.to_string(), task);
        }
    }

    fn to_intervention(
        task_id: &str,
        tier: ExecutionTier,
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
                "platform": WECHAT_CHANNELS_PLATFORM_ID,
                "manual_action_url": WECHAT_CHANNELS_URL,
                "bypass_attempted": false,
            }),
        }
    }

    fn to_success(
        task_id: &str,
        tier: ExecutionTier,
        outcome: ChannelsPublishOutcome,
    ) -> ContentPublishResult {
        ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Succeeded,
            execution_tier: Some(tier),
            remote_item_id: outcome.feed_id,
            remote_url: outcome.feed_url,
            message: Some(outcome.message),
            metadata: outcome.metadata,
        }
    }
}

#[async_trait]
impl PlatformPlugin for WechatChannelsPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: WECHAT_CHANNELS_PLATFORM_ID.to_string(),
            display_name: "WeChat Channels (微信视频号)".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![ContentKind::Video, ContentKind::ImageText],
            supported_tiers: vec![
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: true,
            supports_schedule: true,
            tools: vec![ToolDescriptor {
                name: "wechat_channels_plugin_capabilities".to_string(),
                platform: WECHAT_CHANNELS_PLATFORM_ID.to_string(),
                description: "Return WeChat Channels capability matrix and aliases.".to_string(),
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
        let logged_in = self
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
        let session = AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: WECHAT_CHANNELS_PLATFORM_ID.to_string(),
            node_id: node_id.to_string(),
            status: if logged_in {
                AuthSessionStatus::Authenticated
            } else {
                AuthSessionStatus::AwaitingUserAction
            },
            qr_image_base64: None,
            novnc_url: None,
            message: Some(if logged_in {
                format!("WeChat Channels account '{account_id}' authenticated.")
            } else {
                format!(
                    "Profile initialized (0700) for '{account_id}'. Scan QR code at {WECHAT_CHANNELS_URL} on node '{node_id}'."
                )
            }),
            created_at: now,
            updated_at: now,
        };
        if let Ok(mut guard) = self.auth_sessions.lock() {
            guard.insert(auth_session_id.to_string(), session.clone());
        }
        Ok(session)
    }

    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo> {
        self.auth_sessions
            .lock()
            .ok()
            .and_then(|g| g.get(auth_session_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "wechat_channels auth_session_id '{auth_session_id}' not found"
                ))
            })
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
                "WeChat Channels uses L2 protocol and L3 DOM tiers".into(),
            )),
            ExecutionTier::L2NetworkProtocol => {
                match self.l2_transport.publish_feed(&payload).await {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedChannelsTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::Succeeded,
                            },
                        );
                        Ok(Self::to_success(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        self.record_task(
                            task_id,
                            TrackedChannelsTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                            },
                        );
                        Ok(Self::to_intervention(task_id, tier, msg))
                    }
                    Err(e) => Err(e),
                }
            }
            ExecutionTier::L3BrowserDom => {
                match self.l3_driver.publish_via_dom(&profile_dir, &payload).await {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedChannelsTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::Succeeded,
                            },
                        );
                        Ok(Self::to_success(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        self.record_task(
                            task_id,
                            TrackedChannelsTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                            },
                        );
                        Ok(Self::to_intervention(task_id, tier, msg))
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
                CoreError::NotFound(format!("no WeChat Channels task mapped to '{task_id}'"))
            })?;
        if task.status != PublishTaskStatus::NeedsIntervention {
            return Err(CoreError::Conflict("task not in needs_intervention".into()));
        }
        let profile_dir = self.ensure_account_profile(&task.payload.account_id)?;
        let res = match task.tier {
            ExecutionTier::L2NetworkProtocol => self.l2_transport.publish_feed(&task.payload).await,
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
                    }
                }
                Ok(Self::to_success(task_id, task.tier, outcome))
            }
            Err(CoreError::InterventionRequired(msg)) => {
                Ok(Self::to_intervention(task_id, task.tier, msg))
            }
            Err(e) => Err(e),
        }
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let mut guard = self
            .tasks
            .lock()
            .map_err(|_| CoreError::Internal("wechat_channels tasks lock poisoned".into()))?;
        let Some(entry) = guard.get_mut(task_id) else {
            return Err(CoreError::NotFound(format!(
                "no WeChat Channels task mapped to '{task_id}'"
            )));
        };
        if entry.status.is_terminal() {
            return Err(CoreError::Conflict("task already terminal".into()));
        }
        entry.status = PublishTaskStatus::Cancelled;
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Cancelled,
            execution_tier: Some(entry.tier),
            remote_item_id: None,
            remote_url: None,
            message: Some("WeChat Channels task cancelled".into()),
            metadata: json!({ "platform": WECHAT_CHANNELS_PLATFORM_ID }),
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, _args: Value) -> CoreResult<Value> {
        match tool_name {
            "wechat_channels_plugin_capabilities" => Ok(json!({
                "platform": WECHAT_CHANNELS_PLATFORM_ID,
                "aliases": WECHAT_CHANNELS_ALIASES,
                "supported_kinds": ["video", "image_text"],
                "supported_modes": ["publish_now", "draft", "scheduled"],
                "supported_tiers": ["l2_network_protocol", "l3_browser_dom"],
                "auth_url": WECHAT_CHANNELS_URL,
            })),
            other => Err(CoreError::NotFound(format!(
                "unknown wechat_channels custom tool '{other}'"
            ))),
        }
    }
}
