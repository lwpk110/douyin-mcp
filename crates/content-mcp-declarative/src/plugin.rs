use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use content_mcp_core::{
    AuthSessionInfo, AuthSessionStatus, ContentPublishRequest, ContentPublishResult, CoreError,
    CoreResult, ExecutionTier, PlatformDescriptor, PlatformPlugin, PublishTaskStatus,
};
use serde_json::{json, Map, Value};

use crate::l2::L2ProtocolRunner;
use crate::l3::{DomDriver, L3DomRunner};
use crate::manifest::DeclarativePluginManifest;
use crate::template::TemplateContext;

/// Runtime `PlatformPlugin` implementation backed by a [`DeclarativePluginManifest`].
pub struct DeclarativePlugin {
    manifest: DeclarativePluginManifest,
    l2: L2ProtocolRunner,
    dom_driver: Option<Arc<dyn DomDriver>>,
    session_headers: Arc<RwLock<BTreeMap<String, String>>>,
    auth_sessions: Arc<RwLock<BTreeMap<String, AuthSessionInfo>>>,
}

impl DeclarativePlugin {
    pub fn new(manifest: DeclarativePluginManifest) -> Self {
        Self {
            manifest,
            l2: L2ProtocolRunner::new(),
            dom_driver: None,
            session_headers: Arc::new(RwLock::new(BTreeMap::new())),
            auth_sessions: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_dom_driver(mut self, driver: Arc<dyn DomDriver>) -> Self {
        self.dom_driver = Some(driver);
        self
    }

    pub fn with_session_headers(self, headers: BTreeMap<String, String>) -> Self {
        if let Ok(mut guard) = self.session_headers.write() {
            *guard = headers;
        }
        self
    }

    pub fn manifest(&self) -> &DeclarativePluginManifest {
        &self.manifest
    }

    fn current_session_headers(&self) -> BTreeMap<String, String> {
        self.session_headers
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn build_publish_input(request: &ContentPublishRequest) -> Value {
        let mut map = Map::new();
        map.insert("tenant_id".into(), json!(request.tenant_id));
        map.insert("account_id".into(), json!(request.account_id));
        map.insert("platform".into(), json!(request.platform));
        map.insert("kind".into(), json!(request.kind.as_str()));
        map.insert("title".into(), json!(request.title));
        map.insert("description".into(), json!(request.description));
        map.insert("body".into(), json!(request.description));
        map.insert("hashtags".into(), json!(request.hashtags));
        if let Some(extra_obj) = request.extra.as_object() {
            for (k, v) in extra_obj {
                map.insert(k.clone(), v.clone());
            }
        }
        Value::Object(map)
    }

    fn render_output_mapping(
        mapping: &BTreeMap<String, String>,
        ctx: &TemplateContext,
    ) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (k, tmpl) in mapping {
            if let Ok(val) = ctx.render_str(tmpl) {
                out.insert(k.clone(), val);
            }
        }
        out
    }
}

#[async_trait]
impl PlatformPlugin for DeclarativePlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        self.manifest.to_descriptor()
    }

    async fn start_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        node_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let now = Utc::now();
        let mut status = AuthSessionStatus::AwaitingUserAction;
        let mut message = Some(format!(
            "capture session cookies/headers for declarative plugin '{}'",
            self.manifest.id
        ));

        if let Some(probe) = &self.manifest.auth_probe {
            let ctx =
                TemplateContext::default().with_session_headers(self.current_session_headers());
            if let Ok(true) = self
                .l2
                .probe_auth(&self.manifest.base_url, probe, &ctx)
                .await
            {
                status = AuthSessionStatus::Authenticated;
                message = Some("auth_probe verified active session".into());
            }
        }

        let info = AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: self.manifest.id.clone(),
            node_id: node_id.to_string(),
            status,
            qr_image_base64: None,
            novnc_url: None,
            message,
            created_at: now,
            updated_at: now,
        };
        if let Ok(mut guard) = self.auth_sessions.write() {
            guard.insert(auth_session_id.to_string(), info.clone());
        }
        Ok(info)
    }

    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo> {
        let stored = self
            .auth_sessions
            .read()
            .ok()
            .and_then(|g| g.get(auth_session_id).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!("auth session '{auth_session_id}' not found"))
            })?;
        Ok(stored)
    }

    async fn publish(
        &self,
        task_id: &str,
        tier: ExecutionTier,
        request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        let Some(action) = &self.manifest.actions.publish else {
            return Err(CoreError::Unsupported(format!(
                "declarative plugin '{}' does not define actions.publish",
                self.manifest.id
            )));
        };

        let input = Self::build_publish_input(request);
        let mut ctx = TemplateContext::from_input_value(&input)
            .with_session_headers(self.current_session_headers());

        let raw_response = match tier {
            ExecutionTier::L2NetworkProtocol => {
                self.l2
                    .execute_steps(&self.manifest.base_url, &action.steps, &mut ctx)
                    .await?
            }
            ExecutionTier::L3BrowserDom => {
                let driver = self.dom_driver.as_ref().ok_or_else(|| {
                    CoreError::TierUnavailable("no L3 DomDriver configured for plugin".into())
                })?;
                let extracted =
                    L3DomRunner::execute_steps(driver.as_ref(), &action.dom_fallback, &mut ctx)
                        .await?;
                Value::Object(extracted)
            }
            ExecutionTier::L1Official => {
                return Err(CoreError::Unsupported(
                    "declarative plugins do not support L1Official tier".into(),
                ));
            }
        };

        let mapped = Self::render_output_mapping(&action.output_mapping, &ctx);
        let remote_item_id = mapped.get("remote_item_id").cloned().or_else(|| {
            raw_response
                .get("id")
                .or_else(|| raw_response.get("post_id"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
        });
        let remote_url = mapped.get("remote_url").cloned().or_else(|| {
            raw_response
                .get("url")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });

        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Succeeded,
            execution_tier: Some(tier),
            remote_item_id,
            remote_url,
            message: Some(format!(
                "published via declarative plugin '{}' ({})",
                self.manifest.id,
                tier.as_str()
            )),
            metadata: json!({
                "response": raw_response,
                "output_mapping": mapped,
            }),
        })
    }

    async fn resume_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Running,
            execution_tier: Some(ExecutionTier::L3BrowserDom),
            remote_item_id: None,
            remote_url: None,
            message: Some("declarative task resume acknowledged".into()),
            metadata: Value::Null,
        })
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Cancelled,
            execution_tier: None,
            remote_item_id: None,
            remote_url: None,
            message: Some("declarative task cancelled".into()),
            metadata: Value::Null,
        })
    }

    async fn call_custom_tool(&self, tool_name: &str, args: Value) -> CoreResult<Value> {
        let Some(tool) = self
            .manifest
            .custom_tools
            .iter()
            .find(|t| t.name == tool_name)
        else {
            return Err(CoreError::NotFound(format!(
                "declarative plugin '{}' has no custom tool '{tool_name}'",
                self.manifest.id
            )));
        };

        let mut ctx = TemplateContext::from_input_value(&args)
            .with_session_headers(self.current_session_headers());

        let l2_err = if !tool.steps.is_empty() {
            match self
                .l2
                .execute_steps(&self.manifest.base_url, &tool.steps, &mut ctx)
                .await
            {
                Ok(resp) => {
                    let mapped = Self::render_output_mapping(&tool.output_mapping, &ctx);
                    return Ok(json!({
                        "platform": self.manifest.id,
                        "tool": tool_name,
                        "tier": ExecutionTier::L2NetworkProtocol.as_str(),
                        "response": resp,
                        "extracted": mapped,
                    }));
                }
                Err(err) if err.allows_tier_fallback() => Some(err),
                Err(err) => return Err(err),
            }
        } else {
            None
        };

        if !tool.dom_fallback.is_empty() {
            if let Some(driver) = &self.dom_driver {
                let extracted =
                    L3DomRunner::execute_steps(driver.as_ref(), &tool.dom_fallback, &mut ctx)
                        .await?;
                return Ok(json!({
                    "platform": self.manifest.id,
                    "tool": tool_name,
                    "tier": ExecutionTier::L3BrowserDom.as_str(),
                    "extracted": extracted,
                }));
            }
        }

        Err(l2_err.unwrap_or_else(|| {
            CoreError::TierUnavailable(format!(
                "custom tool '{tool_name}' has no executable L2 or L3 tier"
            ))
        }))
    }
}
