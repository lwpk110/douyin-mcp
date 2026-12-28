//! Built-in Baijiahao (百家号) `PlatformPlugin` implementation.
//!
//! Supports `Article` (with Markdown/HTML rich-text normalization, summary, cover, and embedded
//! image upload), `ImageText`, and `Video` across `PublishNow`, `Draft`, and `Scheduled` modes.
//! Uses L2 protocol first with L3 `baijiahao.baidu.com` CDP DOM fallback. Risk-control or
//! captcha events pause execution into [`PublishTaskStatus::NeedsIntervention`] without bypass.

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

pub const BAIJIAHAO_PLATFORM_ID: &str = "baijiahao";
pub const BAIJIAHAO_ALIASES: &[&str] = &["bjh"];
pub const BJH_HOME_URL: &str = "https://baijiahao.baidu.com";
pub const BJH_EDITOR_URL: &str = "https://baijiahao.baidu.com/builder/rc/edit?type=news";

/// Session cookies/tokens captured from an authenticated `baijiahao.baidu.com` browser profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BjhSession {
    pub account_id: String,
    pub cookie_header: String,
    pub app_id: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl BjhSession {
    pub fn is_authenticated_cookie(cookie: &str) -> bool {
        let lower = cookie.to_ascii_lowercase();
        lower.contains("bduss=") || lower.contains("ptoken=") || lower.contains("stoken=")
    }
}

/// Normalized Baijiahao content payload dispatched to L2 or L3 execution layers.
#[derive(Debug, Clone)]
pub struct BjhContentPayload {
    pub account_id: String,
    pub kind: ContentKind,
    pub title: String,
    pub summary: Option<String>,
    /// Raw or normalized HTML body for `Article`, plain text for `ImageText` / `Video`.
    pub body_html: String,
    pub hashtags: Vec<String>,
    pub media_paths: Vec<PathBuf>,
    pub cover_path: Option<PathBuf>,
    pub mode: PublishMode,
    pub extra: Value,
}

/// Outcome returned by Baijiahao L2 protocol or L3 DOM execution.
#[derive(Debug, Clone)]
pub struct BjhPublishOutcome {
    pub item_id: Option<String>,
    pub item_url: Option<String>,
    pub message: String,
    pub metadata: Value,
}

/// Normalize Markdown or HTML article input into clean HTML suitable for Baijiahao's editor.
///
/// If the input already contains common block-level HTML tags, it is returned trimmed as-is.
/// Otherwise Markdown headings (`#`/`##`/`###`), unordered lists (`- `), bold (`**...**`),
/// images (`![alt](url)`), and paragraphs are converted to semantic HTML.
pub fn normalize_article_html(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("<p>")
        || lower.contains("<h1>")
        || lower.contains("<h2>")
        || lower.contains("<div>")
        || lower.contains("<article>")
    {
        return trimmed.to_string();
    }

    let mut out = String::new();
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
        if let Some(rest) = l.strip_prefix("### ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!("<h3>{}</h3>\n", format_inline_md(rest)));
        } else if let Some(rest) = l.strip_prefix("## ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!("<h2>{}</h2>\n", format_inline_md(rest)));
        } else if let Some(rest) = l.strip_prefix("# ") {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!("<h1>{}</h1>\n", format_inline_md(rest)));
        } else if let Some(rest) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
            if !in_list {
                out.push_str("<ul>\n");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>\n", format_inline_md(rest)));
        } else if let Some((alt, url)) = parse_md_image(l) {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!(
                "<figure><img src=\"{}\" alt=\"{}\"/></figure>\n",
                escape_html(url),
                escape_html(alt)
            ));
        } else {
            if in_list {
                out.push_str("</ul>\n");
                in_list = false;
            }
            out.push_str(&format!("<p>{}</p>\n", format_inline_md(l)));
        }
    }

    if in_list {
        out.push_str("</ul>\n");
    }
    out.trim_end().to_string()
}

fn parse_md_image(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("![")?;
    let (alt, after_alt) = rest.split_once("](")?;
    let url = after_alt.strip_suffix(')')?;
    Some((alt, url))
}

fn format_inline_md(text: &str) -> String {
    let escaped = escape_html(text);
    let mut out = String::with_capacity(escaped.len());
    let mut rest = escaped.as_str();
    while let Some(start) = rest.find("**") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("**") {
            out.push_str("<strong>");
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

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Injectable L2 network protocol transport for Baijiahao creator endpoints.
#[async_trait]
pub trait BjhProtocolTransport: Send + Sync {
    async fn check_login(&self, account_id: &str) -> CoreResult<bool>;

    async fn upload_media(
        &self,
        account_id: &str,
        kind: ContentKind,
        path: &Path,
    ) -> CoreResult<String>;

    async fn submit_content(
        &self,
        payload: &BjhContentPayload,
        uploaded_media_ids: &[String],
    ) -> CoreResult<BjhPublishOutcome>;
}

/// Injectable L3 CDP browser DOM driver for `baijiahao.baidu.com`.
#[async_trait]
pub trait BjhDomDriver: Send + Sync {
    async fn check_login(&self, account_id: &str, profile_dir: &Path) -> CoreResult<bool>;

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &BjhContentPayload,
    ) -> CoreResult<BjhPublishOutcome>;
}

/// Default L2 protocol transport returning `TierUnavailable` until configured.
#[derive(Debug, Default)]
pub struct UnavailableBjhProtocolTransport;

#[async_trait]
impl BjhProtocolTransport for UnavailableBjhProtocolTransport {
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
            "Baijiahao L2 protocol transport is not configured; falling back to L3 DOM".to_string(),
        ))
    }

    async fn submit_content(
        &self,
        _payload: &BjhContentPayload,
        _uploaded_media_ids: &[String],
    ) -> CoreResult<BjhPublishOutcome> {
        Err(CoreError::TierUnavailable(
            "Baijiahao L2 protocol transport is not configured; falling back to L3 DOM".to_string(),
        ))
    }
}

/// Default L3 DOM driver stub used when no live CDP browser is attached.
#[derive(Debug, Default)]
pub struct StubBjhDomDriver;

#[async_trait]
impl BjhDomDriver for StubBjhDomDriver {
    async fn check_login(&self, _account_id: &str, profile_dir: &Path) -> CoreResult<bool> {
        Ok(profile_dir.join("session.json").exists())
    }

    async fn publish_via_dom(
        &self,
        profile_dir: &Path,
        payload: &BjhContentPayload,
    ) -> CoreResult<BjhPublishOutcome> {
        if !profile_dir.join("session.json").exists() {
            return Err(CoreError::InterventionRequired(format!(
                "Baijiahao login required for account '{}'; complete QR scan at {}",
                payload.account_id, BJH_HOME_URL
            )));
        }
        Err(CoreError::TierUnavailable(
            "Baijiahao L3 live CDP browser driver not attached in this runtime".to_string(),
        ))
    }
}

#[derive(Debug, Clone)]
struct TrackedTask {
    tier: ExecutionTier,
    payload: BjhContentPayload,
    status: PublishTaskStatus,
}

/// Built-in Baijiahao platform plugin (`baijiahao`, alias `bjh`).
pub struct BaijiahaoPlugin {
    profiles_root: PathBuf,
    media_cache: Arc<MediaCache>,
    l2_transport: Arc<dyn BjhProtocolTransport>,
    l3_driver: Arc<dyn BjhDomDriver>,
    auth_sessions: Arc<Mutex<HashMap<String, AuthSessionInfo>>>,
    tasks: Arc<Mutex<HashMap<String, TrackedTask>>>,
}

impl BaijiahaoPlugin {
    pub fn with_default_drivers(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
    ) -> CoreResult<Self> {
        Self::new(
            data_dir,
            media_cache,
            Arc::new(UnavailableBjhProtocolTransport),
            Arc::new(StubBjhDomDriver),
        )
    }

    pub fn new(
        data_dir: PathBuf,
        media_cache: Arc<MediaCache>,
        l2_transport: Arc<dyn BjhProtocolTransport>,
        l3_driver: Arc<dyn BjhDomDriver>,
    ) -> CoreResult<Self> {
        let profiles_root = data_dir.join("profiles").join(BAIJIAHAO_PLATFORM_ID);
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
                "account_id cannot be empty or invalid".into(),
            ));
        }
        let dir = self.profiles_root.join(safe);
        ensure_private_dir(&dir)?;
        Ok(dir)
    }

    async fn build_payload(
        &self,
        request: &ContentPublishRequest,
    ) -> CoreResult<BjhContentPayload> {
        if request.title.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "Baijiahao publish requires a non-empty title".into(),
            ));
        }
        if matches!(request.kind, ContentKind::Video) && request.media.is_empty() {
            return Err(CoreError::InvalidArgument(
                "Baijiahao video publish requires at least one video media item".into(),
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
        {
            Some(self.media_cache.resolve(cover).await?.path)
        } else {
            None
        };

        let body_html = match request.kind {
            ContentKind::Article => normalize_article_html(&request.description),
            ContentKind::ImageText | ContentKind::Video => request.description.clone(),
        };
        let summary = request
            .extra
            .get("summary")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        Ok(BjhContentPayload {
            account_id: request.account_id.clone(),
            kind: request.kind,
            title: request.title.clone(),
            summary,
            body_html,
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
                "platform": BAIJIAHAO_PLATFORM_ID,
                "manual_action_url": BJH_EDITOR_URL,
                "bypass_attempted": false,
            }),
        }
    }

    fn to_success_result(
        task_id: &str,
        tier: ExecutionTier,
        outcome: BjhPublishOutcome,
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
impl PlatformPlugin for BaijiahaoPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: BAIJIAHAO_PLATFORM_ID.to_string(),
            display_name: "Baijiahao (百家号)".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![
                ContentKind::Article,
                ContentKind::ImageText,
                ContentKind::Video,
            ],
            supported_tiers: vec![
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: true,
            supports_schedule: true,
            tools: vec![ToolDescriptor {
                name: "baijiahao_plugin_capabilities".to_string(),
                platform: BAIJIAHAO_PLATFORM_ID.to_string(),
                description: "Return Baijiahao plugin capability matrix, aliases, and editor URLs."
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
            platform: BAIJIAHAO_PLATFORM_ID.to_string(),
            node_id: node_id.to_string(),
            status: if logged_in {
                AuthSessionStatus::Authenticated
            } else {
                AuthSessionStatus::AwaitingUserAction
            },
            qr_image_base64: None,
            novnc_url: None,
            message: Some(if logged_in {
                format!("Baijiahao account '{account_id}' is already authenticated.")
            } else {
                format!(
                    "Profile initialized (0700) for '{account_id}'. Complete QR login at {BJH_HOME_URL} on node '{node_id}'."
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
        let mut session = self
            .auth_sessions
            .lock()
            .ok()
            .and_then(|g| g.get(auth_session_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "baijiahao auth_session_id '{auth_session_id}' not found"
                ))
            })?;
        if session.status == AuthSessionStatus::AwaitingUserAction {
            let profile_dir = self.ensure_account_profile(&session.account_id)?;
            if self
                .l2_transport
                .check_login(&session.account_id)
                .await
                .unwrap_or(false)
                || self
                    .l3_driver
                    .check_login(&session.account_id, &profile_dir)
                    .await
                    .unwrap_or(false)
            {
                session.status = AuthSessionStatus::Authenticated;
                session.updated_at = Utc::now();
                session.message = Some("Baijiahao session verified.".into());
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
                "Baijiahao plugin uses L2 protocol and L3 DOM tiers".to_string(),
            )),
            ExecutionTier::L2NetworkProtocol => {
                let mut uploaded_ids = Vec::with_capacity(payload.media_paths.len());
                for p in &payload.media_paths {
                    match self
                        .l2_transport
                        .upload_media(&payload.account_id, payload.kind, p)
                        .await
                    {
                        Ok(id) => uploaded_ids.push(id),
                        Err(CoreError::InterventionRequired(msg)) => {
                            self.record_task(
                                task_id,
                                TrackedTask {
                                    tier,
                                    payload,
                                    status: PublishTaskStatus::NeedsIntervention,
                                },
                            );
                            return Ok(Self::to_intervention_result(task_id, tier, msg));
                        }
                        Err(e) => return Err(e),
                    }
                }
                match self
                    .l2_transport
                    .submit_content(&payload, &uploaded_ids)
                    .await
                {
                    Ok(outcome) => {
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::Succeeded,
                            },
                        );
                        Ok(Self::to_success_result(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                            },
                        );
                        Ok(Self::to_intervention_result(task_id, tier, msg))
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
                            },
                        );
                        Ok(Self::to_success_result(task_id, tier, outcome))
                    }
                    Err(CoreError::InterventionRequired(msg)) => {
                        self.record_task(
                            task_id,
                            TrackedTask {
                                tier,
                                payload,
                                status: PublishTaskStatus::NeedsIntervention,
                            },
                        );
                        Ok(Self::to_intervention_result(task_id, tier, msg))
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
                CoreError::NotFound(format!("no Baijiahao task mapped to '{task_id}'"))
            })?;
        if task.status != PublishTaskStatus::NeedsIntervention {
            return Err(CoreError::Conflict(format!(
                "task '{task_id}' is not in needs_intervention state"
            )));
        }
        let profile_dir = self.ensure_account_profile(&task.payload.account_id)?;
        let res = match task.tier {
            ExecutionTier::L2NetworkProtocol => {
                let mut uploaded_ids = Vec::with_capacity(task.payload.media_paths.len());
                for p in &task.payload.media_paths {
                    match self
                        .l2_transport
                        .upload_media(&task.payload.account_id, task.payload.kind, p)
                        .await
                    {
                        Ok(id) => uploaded_ids.push(id),
                        Err(CoreError::InterventionRequired(msg)) => {
                            return Ok(Self::to_intervention_result(task_id, task.tier, msg));
                        }
                        Err(e) => return Err(e),
                    }
                }
                self.l2_transport
                    .submit_content(&task.payload, &uploaded_ids)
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
                Ok(Self::to_success_result(task_id, task.tier, outcome))
            }
            Err(CoreError::InterventionRequired(msg)) => {
                Ok(Self::to_intervention_result(task_id, task.tier, msg))
            }
            Err(e) => Err(e),
        }
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        let mut guard = self
            .tasks
            .lock()
            .map_err(|_| CoreError::Internal("baijiahao tasks lock poisoned".into()))?;
        let Some(entry) = guard.get_mut(task_id) else {
            return Err(CoreError::NotFound(format!(
                "no Baijiahao task mapped to '{task_id}'"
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
            message: Some("Baijiahao task cancelled".into()),
            metadata: json!({ "platform": BAIJIAHAO_PLATFORM_ID }),
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, _args: Value) -> CoreResult<Value> {
        match tool_name {
            "baijiahao_plugin_capabilities" => Ok(json!({
                "platform": BAIJIAHAO_PLATFORM_ID,
                "aliases": BAIJIAHAO_ALIASES,
                "supported_kinds": ["article", "image_text", "video"],
                "supported_modes": ["publish_now", "draft", "scheduled"],
                "supported_tiers": ["l2_network_protocol", "l3_browser_dom"],
                "auth_url": BJH_HOME_URL,
                "editor_url": BJH_EDITOR_URL,
            })),
            other => Err(CoreError::NotFound(format!(
                "unknown baijiahao custom tool '{other}'"
            ))),
        }
    }
}
