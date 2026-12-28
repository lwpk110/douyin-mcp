//! Built-in Douyin `PlatformPlugin` implementation adapting `douyin-mcp-browser` (ADR-0002).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use content_mcp_core::{
    AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest, ContentPublishResult,
    CoreError, CoreResult, ExecutionTier, MediaCache, PlatformDescriptor, PlatformPlugin,
    PluginKind, PublishMode, PublishTaskStatus, ToolDescriptor,
};
use douyin_mcp_browser::{
    AccountId, BrowserDriverFactory, CdpBrowserDriverFactory, PublishJobManager, PublishJobState,
    PublishRequest, PublishVisibility, PublisherConfig,
};
use serde_json::{json, Value};

pub const DOUYIN_PLATFORM_ID: &str = "douyin";

/// Douyin platform plugin wrapping `douyin-mcp-browser` for L3 headed CDP publishing
/// and declaring L1 official read-only channel metadata.
pub struct DouyinPlugin {
    manager: Arc<PublishJobManager>,
    media_cache: Arc<MediaCache>,
    auth_sessions: Arc<Mutex<HashMap<String, AuthSessionInfo>>>,
    task_to_job: Arc<Mutex<HashMap<String, String>>>,
}

impl DouyinPlugin {
    /// Construct a production Douyin plugin backed by the native CDP browser driver factory.
    pub fn with_default_driver(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
    ) -> CoreResult<Self> {
        let factory: Arc<dyn BrowserDriverFactory> = Arc::new(CdpBrowserDriverFactory);
        Self::new(data_dir, factory, media_cache)
    }

    /// Construct a Douyin plugin with a custom [`BrowserDriverFactory`] (used in offline tests).
    pub fn new(
        data_dir: PathBuf,
        driver_factory: Arc<dyn BrowserDriverFactory>,
        media_cache: Arc<MediaCache>,
    ) -> CoreResult<Self> {
        let manager =
            PublishJobManager::new(data_dir, PublisherConfig::default(), driver_factory, None)
                .map_err(|e| CoreError::Plugin {
                    plugin: DOUYIN_PLATFORM_ID.to_string(),
                    message: e.to_string(),
                })?;
        Ok(Self {
            manager: Arc::new(manager),
            media_cache,
            auth_sessions: Arc::new(Mutex::new(HashMap::new())),
            task_to_job: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn job_manager(&self) -> Arc<PublishJobManager> {
        Arc::clone(&self.manager)
    }

    fn map_job_state(state: PublishJobState) -> PublishTaskStatus {
        match state {
            PublishJobState::Pending => PublishTaskStatus::Pending,
            PublishJobState::AwaitingAuth => PublishTaskStatus::AwaitingAuth,
            PublishJobState::Uploading
            | PublishJobState::Editing
            | PublishJobState::Checking
            | PublishJobState::Publishing => PublishTaskStatus::Running,
            PublishJobState::NeedsIntervention => PublishTaskStatus::NeedsIntervention,
            PublishJobState::Published => PublishTaskStatus::Succeeded,
            PublishJobState::Failed => PublishTaskStatus::Failed,
            PublishJobState::Cancelled => PublishTaskStatus::Cancelled,
        }
    }

    fn parse_account_id(raw: &str) -> CoreResult<AccountId> {
        AccountId::new(raw).map_err(|e| CoreError::InvalidArgument(e.to_string()))
    }
}

#[async_trait]
impl PlatformPlugin for DouyinPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: DOUYIN_PLATFORM_ID.to_string(),
            display_name: "Douyin (抖音)".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![ContentKind::Video, ContentKind::ImageText],
            supported_tiers: vec![ExecutionTier::L1Official, ExecutionTier::L3BrowserDom],
            supports_draft: false,
            supports_schedule: false,
            tools: vec![ToolDescriptor {
                name: "douyin_plugin_capabilities".to_string(),
                platform: DOUYIN_PLATFORM_ID.to_string(),
                description: "Return Douyin plugin capability matrix and legacy alias mappings."
                    .to_string(),
                input_schema: json!({"type": "object", "properties": {}}),
                read_only: true,
                min_tier: ExecutionTier::L1Official,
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
        let parsed = Self::parse_account_id(account_id)?;
        // Ensure isolated 0700 profile directory exists immediately.
        let _dir = self
            .manager
            .profile_manager()
            .ensure_profile_dir(&parsed)
            .map_err(|e| CoreError::Plugin {
                plugin: DOUYIN_PLATFORM_ID.to_string(),
                message: e.to_string(),
            })?;

        let now = Utc::now();
        let session = AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: DOUYIN_PLATFORM_ID.to_string(),
            node_id: node_id.to_string(),
            status: AuthSessionStatus::AwaitingUserAction,
            qr_image_base64: None,
            novnc_url: None,
            message: Some(format!(
                "Profile initialized for '{account_id}'. Complete QR login in the headed browser window on node '{node_id}'."
            )),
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
                    "douyin auth_session_id '{auth_session_id}' not found"
                ))
            })
    }

    async fn publish(
        &self,
        task_id: &str,
        tier: ExecutionTier,
        request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        match tier {
            ExecutionTier::L1Official => Err(CoreError::Unsupported(
                "douyin-open-cli official API is read-only; falling back to L3 browser automation"
                    .to_string(),
            )),
            ExecutionTier::L2NetworkProtocol => Err(CoreError::Unsupported(
                "Douyin L2 network protocol replay is planned for Phase 2".to_string(),
            )),
            ExecutionTier::L3BrowserDom => {
                if request.kind != ContentKind::Video {
                    return Err(CoreError::Unsupported(format!(
                        "Douyin L3 browser publisher currently supports 'video' only (got '{}')",
                        request.kind.as_str()
                    )));
                }
                if !matches!(request.mode, PublishMode::PublishNow) {
                    return Err(CoreError::Unsupported(
                        "Douyin L3 browser publisher currently supports publish_now only"
                            .to_string(),
                    ));
                }
                let media_ref = request.media.first().ok_or_else(|| {
                    CoreError::InvalidArgument(
                        "video publish requires at least one media item".into(),
                    )
                })?;
                let resolved_video = self.media_cache.resolve(media_ref).await?;
                let account_id = Self::parse_account_id(&request.account_id)?;
                let visibility = match request
                    .extra
                    .get("visibility")
                    .and_then(Value::as_str)
                    .unwrap_or("public")
                {
                    "friends" => PublishVisibility::Friends,
                    "private" => PublishVisibility::Private,
                    _ => PublishVisibility::Public,
                };

                let browser_req = PublishRequest {
                    account_id,
                    video_path: resolved_video.path,
                    title: request.title.clone(),
                    caption: request.description.clone(),
                    hashtags: request.hashtags.clone(),
                    visibility: Some(visibility),
                    idempotency_key: request.idempotency_key.clone(),
                };

                let cdp_endpoint = request
                    .extra
                    .get("cdp_endpoint")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                let job = self
                    .manager
                    .submit_job(browser_req, cdp_endpoint)
                    .await
                    .map_err(|e| CoreError::Plugin {
                        plugin: DOUYIN_PLATFORM_ID.to_string(),
                        message: e.to_string(),
                    })?;

                if let Ok(mut map) = self.task_to_job.lock() {
                    map.insert(task_id.to_string(), job.job_id.clone());
                }

                Ok(ContentPublishResult {
                    task_id: task_id.to_string(),
                    status: Self::map_job_state(job.state),
                    execution_tier: Some(ExecutionTier::L3BrowserDom),
                    remote_item_id: None,
                    remote_url: None,
                    message: job.error.or(job.intervention_guidance),
                    metadata: json!({
                        "douyin_job_id": job.job_id,
                        "media_sha256": resolved_video.sha256,
                        "media_cached_copy": resolved_video.is_cached_copy,
                    }),
                })
            }
        }
    }

    async fn resume_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let job_id = self
            .task_to_job
            .lock()
            .ok()
            .and_then(|m| m.get(task_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!("no Douyin job mapped to task_id '{task_id}'"))
            })?;
        let job = self
            .manager
            .resume_job(&job_id)
            .await
            .map_err(|e| CoreError::Plugin {
                plugin: DOUYIN_PLATFORM_ID.to_string(),
                message: e.to_string(),
            })?;
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: Self::map_job_state(job.state),
            execution_tier: Some(ExecutionTier::L3BrowserDom),
            remote_item_id: None,
            remote_url: None,
            message: job.error.or(job.intervention_guidance),
            metadata: json!({ "douyin_job_id": job.job_id }),
        })
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let job_id = self
            .task_to_job
            .lock()
            .ok()
            .and_then(|m| m.get(task_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!("no Douyin job mapped to task_id '{task_id}'"))
            })?;
        let job = self
            .manager
            .cancel_job(&job_id)
            .await
            .map_err(|e| CoreError::Plugin {
                plugin: DOUYIN_PLATFORM_ID.to_string(),
                message: e.to_string(),
            })?;
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: Self::map_job_state(job.state),
            execution_tier: Some(ExecutionTier::L3BrowserDom),
            remote_item_id: None,
            remote_url: None,
            message: job.error.or(job.intervention_guidance),
            metadata: json!({ "douyin_job_id": job.job_id }),
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, _args: Value) -> CoreResult<Value> {
        match tool_name {
            "douyin_plugin_capabilities" => Ok(json!({
                "platform": DOUYIN_PLATFORM_ID,
                "supported_kinds": ["video", "image_text"],
                "supported_tiers": ["l1_official", "l3_browser_dom"],
                "legacy_aliases": content_mcp_core::legacy_tool_aliases()
                    .iter()
                    .map(|a| json!({
                        "legacy_name": a.legacy_name,
                        "target_tool": a.target_tool,
                        "default_platform": a.default_platform,
                    }))
                    .collect::<Vec<_>>(),
            })),
            other => Err(CoreError::NotFound(format!(
                "unknown douyin custom tool '{other}'"
            ))),
        }
    }
}
