use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use content_mcp_core::{
    ensure_private_dir, AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest,
    ContentPublishResult, CoreError, CoreResult, ExecutionTier, MediaCache, PlatformDescriptor,
    PlatformPlugin, PluginKind, PublishMode, PublishTaskStatus, ToolDescriptor,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const WECHAT_MP_PLATFORM_ID: &str = "wechat_mp";
pub const WECHAT_MP_ALIASES: &[&str] = &["mp"];
pub const WECHAT_MP_DEFAULT_API_BASE: &str = "https://api.weixin.qq.com";
pub const WECHAT_MP_WEB_URL: &str = "https://mp.weixin.qq.com";

/// Configuration for the L1 WeChat Official Account OpenAPI channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WechatMpOfficialConfig {
    pub app_id: Option<String>,
    pub app_secret: Option<String>,
    /// Optional pre-injected access token (useful for managed token refresh or tests).
    pub access_token: Option<String>,
    /// Replaceable API base URL (defaults to `https://api.weixin.qq.com`).
    pub api_base_url: String,
}

impl Default for WechatMpOfficialConfig {
    fn default() -> Self {
        Self {
            app_id: None,
            app_secret: None,
            access_token: None,
            api_base_url: WECHAT_MP_DEFAULT_API_BASE.to_string(),
        }
    }
}

impl WechatMpOfficialConfig {
    pub fn has_credentials(&self) -> bool {
        self.access_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
            || (self.app_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                && self
                    .app_secret
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()))
    }
}

/// Normalized WeChat Official Account payload shared by L1/L2/L3.
#[derive(Debug, Clone)]
pub struct WechatMpPayload {
    pub account_id: String,
    pub kind: ContentKind,
    pub title: String,
    pub author: String,
    pub digest: String,
    pub content_html: String,
    pub cover_path: Option<PathBuf>,
    pub media_paths: Vec<PathBuf>,
    pub mode: PublishMode,
    pub extra: Value,
}

/// Outcome returned by WeChat MP execution tiers.
#[derive(Debug, Clone)]
pub struct WechatMpPublishOutcome {
    pub item_id: Option<String>,
    pub item_url: Option<String>,
    pub message: String,
    pub metadata: Value,
}

/// Convert Markdown content to WeChat Official Account inline-styled HTML typography.
pub fn markdown_to_wechat_html(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("<section") || lower.contains("<p ") || lower.contains("<p>") {
        return trimmed.to_string();
    }

    let mut out = String::from(
        "<section style=\"font-size:16px;line-height:1.75;color:#2c3e50;letter-spacing:0.3px;\">\n",
    );
    let mut in_list = false;

    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix("## ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!(
                "<h2 style=\"font-size:20px;font-weight:700;color:#1a1a1a;border-left:4px solid #07c160;padding-left:10px;margin:20px 0 12px;\">{}</h2>\n",
                format_inline(rest)
            ));
        } else if let Some(rest) = l.strip_prefix("# ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!(
                "<h1 style=\"font-size:24px;font-weight:700;color:#111;margin:16px 0 14px;\">{}</h1>\n",
                format_inline(rest)
            ));
        } else if let Some(rest) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            if !in_list {
                out.push_str("<ul style=\"padding-left:20px;margin:10px 0;\">\n");
                in_list = true;
            }
            out.push_str(&format!(
                "<li style=\"margin:6px 0;\">{}</li>\n",
                format_inline(rest)
            ));
        } else if let Some(rest) = l.strip_prefix("> ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!(
                "<blockquote style=\"border-left:3px solid #d0d7de;padding:6px 12px;color:#57606a;background:#f6f8fa;margin:12px 0;\">{}</blockquote>\n",
                format_inline(rest)
            ));
        } else {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!(
                "<p style=\"margin:12px 0;\">{}</p>\n",
                format_inline(l)
            ));
        }
    }

    if in_list {
        out.push_str("</ul>\n");
    }
    out.push_str("</section>");
    out
}

fn format_inline(input: &str) -> String {
    let escaped = input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let mut out = String::with_capacity(escaped.len());
    let mut rest = escaped.as_str();
    while let Some(start) = rest.find("**") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("**") {
            out.push_str("<strong style=\"color:#111;\">");
            out.push_str(&after[..end]);
            out.push_str("</strong>");
            rest = &after[end + 2..];
        } else {
            out.push_str("**");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Injectable L2 protocol transport for `mp.weixin.qq.com` web session fallback.
#[async_trait]
pub trait WechatMpProtocolTransport: Send + Sync {
    async fn check_login(&self, account_id: &str) -> CoreResult<bool>;

    async fn publish_via_web_protocol(
        &self,
        payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome>;
}

/// Injectable L3 CDP DOM driver for `mp.weixin.qq.com`.
#[async_trait]
pub trait WechatMpDomDriver: Send + Sync {
    async fn check_login(&self, account_id: &str, profile_dir: &Path) -> CoreResult<bool>;

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome>;
}

#[derive(Debug, Default)]
pub struct UnavailableWechatMpProtocolTransport;

#[async_trait]
impl WechatMpProtocolTransport for UnavailableWechatMpProtocolTransport {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(false)
    }

    async fn publish_via_web_protocol(
        &self,
        _payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        Err(CoreError::TierUnavailable(
            "WeChat MP L2 web protocol transport not configured; falling back to L3 DOM".into(),
        ))
    }
}

#[derive(Debug, Default)]
pub struct StubWechatMpDomDriver;

#[async_trait]
impl WechatMpDomDriver for StubWechatMpDomDriver {
    async fn check_login(&self, _account_id: &str, profile_dir: &Path) -> CoreResult<bool> {
        Ok(profile_dir.join("session.json").exists())
    }

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        if !profile_dir.join("session.json").exists() {
            return Err(CoreError::InterventionRequired(format!(
                "WeChat MP login required for '{}'; scan QR code at {}",
                payload.account_id, WECHAT_MP_WEB_URL
            )));
        }
        Err(CoreError::TierUnavailable(
            "WeChat MP L3 live CDP browser driver not attached".into(),
        ))
    }
}

#[derive(Debug, Clone)]
struct TrackedMpTask {
    tier: ExecutionTier,
    payload: WechatMpPayload,
    status: PublishTaskStatus,
}

/// Built-in WeChat Official Account plugin (`wechat_mp`, alias `mp`).
pub struct WechatMpPlugin {
    profiles_root: PathBuf,
    media_cache: Arc<MediaCache>,
    official_config: Option<WechatMpOfficialConfig>,
    http_client: reqwest::Client,
    l2_transport: Arc<dyn WechatMpProtocolTransport>,
    l3_driver: Arc<dyn WechatMpDomDriver>,
    auth_sessions: Arc<Mutex<HashMap<String, AuthSessionInfo>>>,
    tasks: Arc<Mutex<HashMap<String, TrackedMpTask>>>,
}

impl WechatMpPlugin {
    pub fn with_default_drivers(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
        official_config: Option<WechatMpOfficialConfig>,
    ) -> CoreResult<Self> {
        Self::new(
            data_dir,
            media_cache,
            official_config,
            Arc::new(UnavailableWechatMpProtocolTransport),
            Arc::new(StubWechatMpDomDriver),
        )
    }

    pub fn new(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
        official_config: Option<WechatMpOfficialConfig>,
        l2_transport: Arc<dyn WechatMpProtocolTransport>,
        l3_driver: Arc<dyn WechatMpDomDriver>,
    ) -> CoreResult<Self> {
        let profiles_root = data_dir.join("profiles").join(WECHAT_MP_PLATFORM_ID);
        ensure_private_dir(&profiles_root)?;
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| CoreError::Internal(format!("failed to build wechat http client: {e}")))?;
        Ok(Self {
            profiles_root,
            media_cache,
            official_config,
            http_client,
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

    async fn build_payload(&self, request: &ContentPublishRequest) -> CoreResult<WechatMpPayload> {
        match request.kind {
            ContentKind::Article | ContentKind::ImageText => {}
            other => {
                return Err(CoreError::Unsupported(format!(
                    "WeChat MP supports 'article' and 'image_text' only (got '{}')",
                    other.as_str()
                )));
            }
        }
        if request.title.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "WeChat MP publish requires a non-empty title".into(),
            ));
        }

        let mut media_paths = Vec::with_capacity(request.media.len());
        for m in &request.media {
            media_paths.push(self.media_cache.resolve(m).await?.path);
        }
        let cover_path = if let Some(cover) = request
            .cover_horizontal
            .as_ref()
            .or(request.cover_vertical.as_ref())
            .or(request.media.first())
        {
            Some(self.media_cache.resolve(cover).await?.path)
        } else {
            None
        };

        let author = request
            .extra
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let digest = request
            .extra
            .get("digest")
            .or_else(|| request.extra.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let content_html = markdown_to_wechat_html(&request.description);

        Ok(WechatMpPayload {
            account_id: request.account_id.clone(),
            kind: request.kind,
            title: request.title.clone(),
            author,
            digest,
            content_html,
            cover_path,
            media_paths,
            mode: request.mode.clone(),
            extra: request.extra.clone(),
        })
    }

    async fn fetch_access_token(&self, cfg: &WechatMpOfficialConfig) -> CoreResult<String> {
        if let Some(ref token) = cfg.access_token {
            if !token.trim().is_empty() {
                return Ok(token.trim().to_string());
            }
        }
        let app_id = cfg
            .app_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| CoreError::TierUnavailable("missing WeChat MP app_id".into()))?;
        let app_secret = cfg
            .app_secret
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| CoreError::TierUnavailable("missing WeChat MP app_secret".into()))?;

        let base = cfg.api_base_url.trim_end_matches('/');
        let url = format!(
            "{base}/cgi-bin/token?grant_type=client_credential&appid={app_id}&secret={app_secret}"
        );
        let resp =
            self.http_client.get(&url).send().await.map_err(|e| {
                CoreError::TierUnavailable(format!("wechat token request failed: {e}"))
            })?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| CoreError::Protocol(format!("invalid wechat token JSON: {e}")))?;

        if let Some(code) = body.get("errcode").and_then(Value::as_i64) {
            if code != 0 {
                let errmsg = body
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                if code == 48001 || code == 40001 || code == 40164 {
                    return Err(CoreError::TierUnavailable(format!(
                        "wechat official API unavailable (errcode={code}, errmsg={errmsg})"
                    )));
                }
                return Err(CoreError::Plugin {
                    plugin: WECHAT_MP_PLATFORM_ID.to_string(),
                    message: format!("wechat token error {code}: {errmsg}"),
                });
            }
        }

        body.get("access_token")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| CoreError::Protocol("wechat token response missing access_token".into()))
    }

    async fn upload_official_material(
        &self,
        base: &str,
        access_token: &str,
        path: &PathBuf,
    ) -> CoreResult<String> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| CoreError::Media(format!("failed reading cover media: {e}")))?;
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cover.jpg");
        let boundary = "----ContentMcpWechatBoundary7MA4YWxkTrZu0gW";
        let mut body = Vec::with_capacity(bytes.len() + 256);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"media\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let url =
            format!("{base}/cgi-bin/material/add_material?access_token={access_token}&type=image");
        let resp = self
            .http_client
            .post(&url)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| CoreError::TierUnavailable(format!("wechat upload failed: {e}")))?;

        let json: Value = resp
            .json()
            .await
            .map_err(|e| CoreError::Protocol(format!("invalid wechat upload JSON: {e}")))?;

        if let Some(code) = json.get("errcode").and_then(Value::as_i64) {
            if code != 0 {
                let errmsg = json
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                if code == 48001 || code == 40001 {
                    return Err(CoreError::TierUnavailable(format!(
                        "wechat material API unauthorized ({code}: {errmsg})"
                    )));
                }
                return Err(CoreError::Plugin {
                    plugin: WECHAT_MP_PLATFORM_ID.to_string(),
                    message: format!("wechat material error {code}: {errmsg}"),
                });
            }
        }

        json.get("media_id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| CoreError::Protocol("wechat material response missing media_id".into()))
    }

    async fn publish_l1_official(
        &self,
        payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        let Some(ref cfg) = self.official_config else {
            return Err(CoreError::TierUnavailable(
                "WeChat MP L1 official OpenAPI credentials not configured; falling back to L2/L3"
                    .into(),
            ));
        };
        if !cfg.has_credentials() {
            return Err(CoreError::TierUnavailable(
                "WeChat MP L1 official OpenAPI credentials incomplete; falling back to L2/L3"
                    .into(),
            ));
        }

        let base = cfg.api_base_url.trim_end_matches('/');
        let access_token = self.fetch_access_token(cfg).await?;

        let thumb_media_id = if let Some(ref cover) = payload.cover_path {
            Some(
                self.upload_official_material(base, &access_token, cover)
                    .await?,
            )
        } else {
            None
        };

        let mut article_obj = json!({
            "title": payload.title,
            "author": payload.author,
            "digest": payload.digest,
            "content": payload.content_html,
            "need_open_comment": 0,
            "only_fans_can_comment": 0,
        });
        if let Some(ref tid) = thumb_media_id {
            article_obj["thumb_media_id"] = Value::String(tid.clone());
        }

        let draft_resp = self
            .http_client
            .post(format!(
                "{base}/cgi-bin/draft/add?access_token={access_token}"
            ))
            .json(&json!({ "articles": [article_obj] }))
            .send()
            .await
            .map_err(|e| CoreError::TierUnavailable(format!("wechat draft/add failed: {e}")))?;

        let draft_json: Value = draft_resp
            .json()
            .await
            .map_err(|e| CoreError::Protocol(format!("invalid draft/add JSON: {e}")))?;
        if let Some(code) = draft_json.get("errcode").and_then(Value::as_i64) {
            if code != 0 {
                let errmsg = draft_json
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                if code == 48001 || code == 40001 {
                    return Err(CoreError::TierUnavailable(format!(
                        "wechat draft/add unauthorized ({code}: {errmsg})"
                    )));
                }
                return Err(CoreError::Plugin {
                    plugin: WECHAT_MP_PLATFORM_ID.to_string(),
                    message: format!("wechat draft/add error {code}: {errmsg}"),
                });
            }
        }
        let draft_media_id = draft_json
            .get("media_id")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::Protocol("wechat draft/add missing media_id".into()))?
            .to_string();

        if matches!(payload.mode, PublishMode::Draft) {
            return Ok(WechatMpPublishOutcome {
                item_id: Some(draft_media_id.clone()),
                item_url: None,
                message: "saved WeChat MP draft via L1 official OpenAPI".into(),
                metadata: json!({
                    "channel": "l1_official",
                    "draft_media_id": draft_media_id,
                    "thumb_media_id": thumb_media_id,
                }),
            });
        }

        // Publish immediately (or register scheduled metadata) via freepublish/submit.
        let pub_resp = self
            .http_client
            .post(format!(
                "{base}/cgi-bin/freepublish/submit?access_token={access_token}"
            ))
            .json(&json!({ "media_id": draft_media_id }))
            .send()
            .await
            .map_err(|e| {
                CoreError::TierUnavailable(format!("wechat freepublish/submit failed: {e}"))
            })?;

        let pub_json: Value = pub_resp
            .json()
            .await
            .map_err(|e| CoreError::Protocol(format!("invalid freepublish JSON: {e}")))?;
        if let Some(code) = pub_json.get("errcode").and_then(Value::as_i64) {
            if code != 0 {
                let errmsg = pub_json
                    .get("errmsg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                if code == 48001 {
                    return Err(CoreError::TierUnavailable(format!(
                        "wechat freepublish unauthorized ({code}: {errmsg}); falling back to L2/L3"
                    )));
                }
                return Err(CoreError::Plugin {
                    plugin: WECHAT_MP_PLATFORM_ID.to_string(),
                    message: format!("wechat freepublish error {code}: {errmsg}"),
                });
            }
        }
        let publish_id = pub_json
            .get("publish_id")
            .and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
            .unwrap_or_else(|| draft_media_id.clone());

        Ok(WechatMpPublishOutcome {
            item_id: Some(publish_id.clone()),
            item_url: None,
            message: "submitted WeChat MP article via L1 official OpenAPI".into(),
            metadata: json!({
                "channel": "l1_official",
                "draft_media_id": draft_media_id,
                "publish_id": publish_id,
                "thumb_media_id": thumb_media_id,
                "mode": format!("{:?}", payload.mode),
            }),
        })
    }

    fn record_task(&self, task_id: &str, task: TrackedMpTask) {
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
                "platform": WECHAT_MP_PLATFORM_ID,
                "manual_action_url": WECHAT_MP_WEB_URL,
                "bypass_attempted": false,
            }),
        }
    }

    fn to_success(
        task_id: &str,
        tier: ExecutionTier,
        outcome: WechatMpPublishOutcome,
    ) -> ContentPublishResult {
        ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Succeeded,
            execution_tier: Some(tier),
            remote_item_id: outcome.item_id,
            remote_url: outcome.item_url,
            message: Some(outcome.message),
            metadata: outcome.metadata,
        }
    }
}

#[async_trait]
impl PlatformPlugin for WechatMpPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: WECHAT_MP_PLATFORM_ID.to_string(),
            display_name: "WeChat Official Account (微信公众号)".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![ContentKind::Article, ContentKind::ImageText],
            supported_tiers: vec![
                ExecutionTier::L1Official,
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: true,
            supports_schedule: true,
            tools: vec![ToolDescriptor {
                name: "wechat_mp_plugin_capabilities".to_string(),
                platform: WECHAT_MP_PLATFORM_ID.to_string(),
                description:
                    "Return WeChat Official Account capability matrix and L1/L2/L3 status."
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
        let profile_dir = self.ensure_account_profile(account_id)?;
        let official_ready = self
            .official_config
            .as_ref()
            .is_some_and(WechatMpOfficialConfig::has_credentials);
        let logged_in = official_ready
            || self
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
            platform: WECHAT_MP_PLATFORM_ID.to_string(),
            node_id: node_id.to_string(),
            status: if logged_in {
                AuthSessionStatus::Authenticated
            } else {
                AuthSessionStatus::AwaitingUserAction
            },
            qr_image_base64: None,
            novnc_url: None,
            message: Some(if official_ready {
                "WeChat MP L1 official API credentials configured.".into()
            } else if logged_in {
                format!("WeChat MP account '{account_id}' authenticated.")
            } else {
                format!(
                    "Profile initialized (0700) for '{account_id}'. Complete QR scan at {WECHAT_MP_WEB_URL} on node '{node_id}'."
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
                    "wechat_mp auth_session_id '{auth_session_id}' not found"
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
            ExecutionTier::L1Official => match self.publish_l1_official(&payload).await {
                Ok(outcome) => {
                    self.record_task(
                        task_id,
                        TrackedMpTask {
                            tier,
                            payload,
                            status: PublishTaskStatus::Succeeded,
                        },
                    );
                    Ok(Self::to_success(task_id, tier, outcome))
                }
                Err(e) => Err(e),
            },
            ExecutionTier::L2NetworkProtocol => {
                match self.l2_transport.publish_via_web_protocol(&payload).await {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedMpTask {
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
                            TrackedMpTask {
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
                            TrackedMpTask {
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
                            TrackedMpTask {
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
                CoreError::NotFound(format!("no WeChat MP task mapped to '{task_id}'"))
            })?;
        if task.status != PublishTaskStatus::NeedsIntervention {
            return Err(CoreError::Conflict("task not in needs_intervention".into()));
        }
        let profile_dir = self.ensure_account_profile(&task.payload.account_id)?;
        let res = match task.tier {
            ExecutionTier::L2NetworkProtocol => {
                self.l2_transport
                    .publish_via_web_protocol(&task.payload)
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
            .map_err(|_| CoreError::Internal("wechat_mp tasks lock poisoned".into()))?;
        let Some(entry) = guard.get_mut(task_id) else {
            return Err(CoreError::NotFound(format!(
                "no WeChat MP task mapped to '{task_id}'"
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
            message: Some("WeChat MP task cancelled".into()),
            metadata: json!({ "platform": WECHAT_MP_PLATFORM_ID }),
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, _args: Value) -> CoreResult<Value> {
        match tool_name {
            "wechat_mp_plugin_capabilities" => Ok(json!({
                "platform": WECHAT_MP_PLATFORM_ID,
                "aliases": WECHAT_MP_ALIASES,
                "supported_kinds": ["article", "image_text"],
                "supported_modes": ["publish_now", "draft", "scheduled"],
                "supported_tiers": ["l1_official", "l2_network_protocol", "l3_browser_dom"],
                "l1_configured": self.official_config.as_ref().is_some_and(WechatMpOfficialConfig::has_credentials),
                "web_url": WECHAT_MP_WEB_URL,
            })),
            other => Err(CoreError::NotFound(format!(
                "unknown wechat_mp custom tool '{other}'"
            ))),
        }
    }
}
