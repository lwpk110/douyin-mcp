use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use axum::http::request::Parts;
use chrono::Utc;
use content_mcp_core::{
    resolve_legacy_tool_alias, resolve_platform_alias, ContentKind, ContentPublishRequest,
    ExecutionTier, MediaRef, PluginRegistry, PublishMode, PublishTaskRecord, PublishTaskStatus,
    ToolDescriptor,
};
use content_mcp_declarative::{DeclarativePlugin, DeclarativePluginManifest, PluginHotReloader};
use content_mcp_external_plugin::ExternalPluginManager;
use content_mcp_recorder::{
    DeclarativeVerifier, NetworkRecorder, RecorderSession, RefineOptions, Refiner,
};
use content_mcp_storage::{Storage, TenantRecord};
use rmcp::{
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    tool, tool_router, ErrorData as McpError, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::hub::NodeHub;

/// Active or stopped Web-to-MCP recorder entry held by the control plane.
#[derive(Clone)]
pub enum RecorderSlot {
    Active(NetworkRecorder),
    Stopped(RecorderSession),
}

/// Shared control-plane state passed into HTTP middleware and MCP handlers.
#[derive(Clone)]
pub struct ControlPlaneState {
    pub storage: Arc<dyn Storage>,
    pub hub: NodeHub,
    pub registry: PluginRegistry,
    pub node_token: String,
    pub default_tenant_id: String,
    pub declarative_reloader: Option<PluginHotReloader>,
    pub external_manager: ExternalPluginManager,
    pub recorders: Arc<RwLock<BTreeMap<String, RecorderSlot>>>,
}

impl ControlPlaneState {
    pub fn with_extensions(
        storage: Arc<dyn Storage>,
        hub: NodeHub,
        registry: PluginRegistry,
        node_token: String,
        default_tenant_id: String,
        declarative_reloader: Option<PluginHotReloader>,
        external_manager: ExternalPluginManager,
    ) -> Self {
        Self {
            storage,
            hub,
            registry,
            node_token,
            default_tenant_id,
            declarative_reloader,
            external_manager,
            recorders: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RecorderSessionStartParams {
    pub target_url: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RecorderSessionStopParams {
    pub session_id: String,
    #[serde(default)]
    pub har_json: Option<String>,
    #[serde(default)]
    pub cdp_events: Vec<Value>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RecorderExportTemplateParams {
    pub session_id: String,
    pub plugin_id: String,
    pub display_name: String,
    #[serde(default)]
    pub custom_tool_name: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct DeclarativeValidateParams {
    pub manifest: String,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub sample_input: Option<Value>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct DeclarativeRegisterParams {
    pub manifest: String,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default = "default_true")]
    pub persist: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct AccountAuthStartParams {
    pub account_id: String,
    pub platform: String,
    #[serde(default)]
    pub node_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct AccountAuthStatusParams {
    pub auth_session_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ContentPublishParams {
    pub account_id: String,
    pub platform: String,
    #[serde(default = "default_video_kind")]
    pub kind: ContentKind,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub hashtags: Vec<String>,
    #[serde(default)]
    pub media: Vec<MediaRef>,
    #[serde(default)]
    pub mode: PublishMode,
    #[serde(default)]
    pub cover_horizontal: Option<MediaRef>,
    #[serde(default)]
    pub cover_vertical: Option<MediaRef>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub preferred_tier: Option<ExecutionTier>,
    #[serde(default)]
    pub extra: Value,
}

fn default_video_kind() -> ContentKind {
    ContentKind::Video
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct TaskIdParams {
    pub task_id: String,
}

#[derive(Clone)]
pub struct ContentMcpServer {
    state: Arc<ControlPlaneState>,
    tool_router: ToolRouter<Self>,
}

impl ContentMcpServer {
    pub fn new(state: Arc<ControlPlaneState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }

    fn tenant_id_from_context(&self, context: &RequestContext<RoleServer>) -> String {
        context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<TenantRecord>())
            .map(|t| t.tenant_id.clone())
            .unwrap_or_else(|| self.state.default_tenant_id.clone())
    }

    fn json_ok<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
        let text = serde_json::to_string_pretty(value)
            .map_err(|e| McpError::internal_error(format!("serialize error: {e}"), None))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    fn json_err(code: &str, message: impl Into<String>) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(
            json!({ "error": code, "message": message.into() }).to_string(),
        )])
    }
}

#[tool_router]
impl ContentMcpServer {
    #[tool(
        name = "platform_list",
        description = "List registered content platform plugins, supported content kinds, execution tiers, and dynamic tools.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn platform_list(&self) -> Result<CallToolResult, McpError> {
        let mut platforms = self.state.registry.list_descriptors();
        let mut seen: BTreeSet<String> = platforms.iter().map(|p| p.id.clone()).collect();
        let nodes = self.state.storage.list_nodes().await.unwrap_or_default();
        for node in &nodes {
            for pid in &node.capability.platforms {
                if seen.insert(pid.clone()) {
                    let tools: Vec<ToolDescriptor> = node
                        .capability
                        .custom_tools
                        .iter()
                        .filter(|t| t.platform == *pid)
                        .cloned()
                        .collect();
                    platforms.push(content_mcp_core::PlatformDescriptor {
                        id: pid.clone(),
                        display_name: pid.clone(),
                        kind: content_mcp_core::PluginKind::BuiltinRust,
                        supported_kinds: default_kinds_for_platform(pid),
                        supported_tiers: node.capability.supported_tiers.clone(),
                        supports_draft: pid != "douyin",
                        supports_schedule: pid != "douyin",
                        tools,
                    });
                }
            }
        }
        let legacy_aliases: Vec<Value> = content_mcp_core::legacy_tool_aliases()
            .iter()
            .map(|a| {
                json!({
                    "legacy_name": a.legacy_name,
                    "target_tool": a.target_tool,
                    "default_platform": a.default_platform,
                })
            })
            .collect();
        Self::json_ok(&json!({
            "platforms": platforms,
            "online_node_count": nodes.iter().filter(|n| n.status == content_mcp_core::NodeStatus::Online).count(),
            "legacy_aliases": legacy_aliases,
        }))
    }

    #[tool(
        name = "node_list",
        description = "List registered execution nodes, online status, capabilities, and last heartbeat.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn node_list(&self) -> Result<CallToolResult, McpError> {
        let nodes = self
            .state
            .storage
            .list_nodes()
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Self::json_ok(&json!({ "nodes": nodes }))
    }

    #[tool(
        name = "account_auth_start",
        description = "Start an async authentication session on the account's affinity execution node (returns auth_session_id, status, and reserved QR/noVNC fields).",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn account_auth_start(
        &self,
        Parameters(params): Parameters<AccountAuthStartParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let platform = resolve_platform_alias(&params.platform).to_string();
        let existing = self
            .state
            .storage
            .get_account(&tenant_id, &params.account_id, &platform)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let preferred_node = params
            .node_id
            .as_deref()
            .or_else(|| existing.as_ref().map(|a| a.node_id.as_str()));

        let node_id = match self.state.hub.select_node(&platform, preferred_node).await {
            Ok(id) => id,
            Err(e) => return Ok(Self::json_err("node_unavailable", e.to_string())),
        };

        let _ = self
            .state
            .storage
            .bind_account(&tenant_id, &params.account_id, &platform, &node_id)
            .await;

        let lock = self
            .state
            .hub
            .account_lock(&tenant_id, &platform, &params.account_id);
        let _guard = lock.lock().await;

        let auth_session_id = Uuid::new_v4().to_string();
        match self
            .state
            .hub
            .dispatch_auth_start(
                &node_id,
                &tenant_id,
                &params.account_id,
                &platform,
                &auth_session_id,
            )
            .await
        {
            Ok(session) => {
                let _ = self.state.storage.upsert_auth_session(&session).await;
                let _ = self
                    .state
                    .storage
                    .update_account_auth(
                        &tenant_id,
                        &params.account_id,
                        &params.platform,
                        session.status,
                    )
                    .await;
                Self::json_ok(&session)
            }
            Err(e) => Ok(Self::json_err("auth_start_failed", e.to_string())),
        }
    }

    #[tool(
        name = "account_auth_status",
        description = "Query the status of an async authentication session by auth_session_id.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn account_auth_status(
        &self,
        Parameters(params): Parameters<AccountAuthStatusParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let stored = self
            .state
            .storage
            .get_auth_session(&tenant_id, &params.auth_session_id)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let Some(stored) = stored else {
            return Ok(Self::json_err(
                "auth_session_not_found",
                format!("auth_session_id '{}' not found", params.auth_session_id),
            ));
        };

        if let Ok(fresh) = self
            .state
            .hub
            .dispatch_auth_status(&stored.node_id, &stored.platform, &stored.auth_session_id)
            .await
        {
            let _ = self.state.storage.upsert_auth_session(&fresh).await;
            let _ = self
                .state
                .storage
                .update_account_auth(&tenant_id, &fresh.account_id, &fresh.platform, fresh.status)
                .await;
            return Self::json_ok(&fresh);
        }

        Self::json_ok(&stored)
    }

    #[tool(
        name = "content_publish",
        description = "Publish, save as draft, or schedule content (video, image_text, article) via the account's affinity execution node with idempotency and serial account locking.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn content_publish(
        &self,
        Parameters(params): Parameters<ContentPublishParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let platform = resolve_platform_alias(&params.platform).to_string();
        let idempotency_key = params
            .idempotency_key
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        if let Some(existing) = self
            .state
            .storage
            .find_task_by_idempotency(&tenant_id, &idempotency_key)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        {
            return Self::json_ok(&json!({
                "deduplicated": true,
                "task": existing,
            }));
        }

        let bound_node = self
            .state
            .storage
            .get_account(&tenant_id, &params.account_id, &platform)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
            .map(|a| a.node_id);

        let node_id = match self
            .state
            .hub
            .select_node(&platform, bound_node.as_deref())
            .await
        {
            Ok(id) => id,
            Err(e) => return Ok(Self::json_err("node_unavailable", e.to_string())),
        };

        if bound_node.is_none() {
            let _ = self
                .state
                .storage
                .bind_account(&tenant_id, &params.account_id, &platform, &node_id)
                .await;
        }

        let task_id = Uuid::new_v4().to_string();
        let req = ContentPublishRequest {
            tenant_id: tenant_id.clone(),
            account_id: params.account_id.clone(),
            platform: platform.clone(),
            kind: params.kind,
            title: params.title,
            description: params.description,
            hashtags: params.hashtags,
            media: params.media,
            mode: params.mode,
            cover_horizontal: params.cover_horizontal,
            cover_vertical: params.cover_vertical,
            idempotency_key: Some(idempotency_key.clone()),
            preferred_tier: params.preferred_tier,
            extra: params.extra,
        };
        let now = Utc::now();
        let record = PublishTaskRecord {
            task_id: task_id.clone(),
            tenant_id: tenant_id.clone(),
            account_id: params.account_id.clone(),
            platform: platform.clone(),
            node_id: Some(node_id.clone()),
            idempotency_key,
            kind: params.kind,
            status: PublishTaskStatus::Queued,
            execution_tier: params.preferred_tier,
            request_json: serde_json::to_value(&req).unwrap_or(Value::Null),
            result_json: None,
            message: Some("dispatched to affinity execution node".into()),
            created_at: now,
            updated_at: now,
        };
        self.state
            .storage
            .create_task(&record)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let lock = self
            .state
            .hub
            .account_lock(&tenant_id, &platform, &params.account_id);
        let _guard = lock.lock().await;

        match self
            .state
            .hub
            .dispatch_publish(&node_id, &task_id, req)
            .await
        {
            Ok(result) => {
                let res_val = serde_json::to_value(&result).ok();
                let _ = self
                    .state
                    .storage
                    .update_task_state(
                        &task_id,
                        result.status,
                        res_val.as_ref(),
                        result.message.as_deref(),
                    )
                    .await;
                Self::json_ok(&json!({
                    "deduplicated": false,
                    "task_id": task_id,
                    "node_id": node_id,
                    "result": result,
                }))
            }
            Err(e) => {
                let msg = e.to_string();
                let status = if matches!(e, content_mcp_core::CoreError::InterventionRequired(_)) {
                    PublishTaskStatus::NeedsIntervention
                } else {
                    PublishTaskStatus::Failed
                };
                let _ = self
                    .state
                    .storage
                    .update_task_state(&task_id, status, None, Some(&msg))
                    .await;
                Ok(Self::json_err("publish_dispatch_failed", msg))
            }
        }
    }

    #[tool(
        name = "content_publish_status",
        description = "Query the persisted status and result of a content publish task by task_id.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn content_publish_status(
        &self,
        Parameters(params): Parameters<TaskIdParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let task = self
            .state
            .storage
            .get_task(&tenant_id, &params.task_id)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        match task {
            Some(t) => Self::json_ok(&t),
            None => Ok(Self::json_err(
                "task_not_found",
                format!("task_id '{}' not found", params.task_id),
            )),
        }
    }

    #[tool(
        name = "content_publish_resume",
        description = "Resume a task paused in needs_intervention after human verification.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn content_publish_resume(
        &self,
        Parameters(params): Parameters<TaskIdParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let Some(task) = self
            .state
            .storage
            .get_task(&tenant_id, &params.task_id)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        else {
            return Ok(Self::json_err(
                "task_not_found",
                format!("task_id '{}' not found", params.task_id),
            ));
        };
        let Some(node_id) = task.node_id.as_deref() else {
            return Ok(Self::json_err("node_missing", "task has no assigned node"));
        };
        let lock = self
            .state
            .hub
            .account_lock(&tenant_id, &task.platform, &task.account_id);
        let _guard = lock.lock().await;
        match self
            .state
            .hub
            .dispatch_resume(node_id, &task.platform, &task.account_id, &task.task_id)
            .await
        {
            Ok(result) => {
                let res_val = serde_json::to_value(&result).ok();
                let _ = self
                    .state
                    .storage
                    .update_task_state(
                        &task.task_id,
                        result.status,
                        res_val.as_ref(),
                        result.message.as_deref(),
                    )
                    .await;
                Self::json_ok(&result)
            }
            Err(e) => Ok(Self::json_err("resume_failed", e.to_string())),
        }
    }

    #[tool(
        name = "content_publish_cancel",
        description = "Cancel a publish task before irreversible submission.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn content_publish_cancel(
        &self,
        Parameters(params): Parameters<TaskIdParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let tenant_id = self.tenant_id_from_context(&context);
        let Some(task) = self
            .state
            .storage
            .get_task(&tenant_id, &params.task_id)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        else {
            return Ok(Self::json_err(
                "task_not_found",
                format!("task_id '{}' not found", params.task_id),
            ));
        };
        let Some(node_id) = task.node_id.as_deref() else {
            return Ok(Self::json_err("node_missing", "task has no assigned node"));
        };
        let lock = self
            .state
            .hub
            .account_lock(&tenant_id, &task.platform, &task.account_id);
        let _guard = lock.lock().await;
        match self
            .state
            .hub
            .dispatch_cancel(node_id, &task.platform, &task.account_id, &task.task_id)
            .await
        {
            Ok(result) => {
                let res_val = serde_json::to_value(&result).ok();
                let _ = self
                    .state
                    .storage
                    .update_task_state(
                        &task.task_id,
                        result.status,
                        res_val.as_ref(),
                        result.message.as_deref(),
                    )
                    .await;
                Self::json_ok(&result)
            }
            Err(e) => Ok(Self::json_err("cancel_failed", e.to_string())),
        }
    }

    #[tool(
        name = "plugin_list",
        description = "List all unified plugins (built-in Rust, declarative YAML/JSON, external MCP) and dynamic tools across control plane and connected nodes.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn plugin_list(&self) -> Result<CallToolResult, McpError> {
        let mut local_plugins = self.state.registry.list_descriptors();
        let mut seen_plugins: BTreeSet<String> =
            local_plugins.iter().map(|p| p.id.clone()).collect();
        let nodes = self.state.storage.list_nodes().await.unwrap_or_default();
        for node in &nodes {
            for pid in &node.capability.platforms {
                if seen_plugins.insert(pid.clone()) {
                    let tools: Vec<ToolDescriptor> = node
                        .capability
                        .custom_tools
                        .iter()
                        .filter(|t| t.platform == *pid)
                        .cloned()
                        .collect();
                    local_plugins.push(content_mcp_core::PlatformDescriptor {
                        id: pid.clone(),
                        display_name: pid.clone(),
                        kind: content_mcp_core::PluginKind::BuiltinRust,
                        supported_kinds: default_kinds_for_platform(pid),
                        supported_tiers: node.capability.supported_tiers.clone(),
                        supports_draft: pid != "douyin",
                        supports_schedule: pid != "douyin",
                        tools,
                    });
                }
            }
        }
        let node_tools = self.state.hub.list_node_tools().await;
        let mut all_tools = self.state.registry.list_all_tools();
        let mut seen: BTreeSet<String> = all_tools.iter().map(|t| t.name.clone()).collect();
        for t in node_tools {
            if seen.insert(t.name.clone()) {
                all_tools.push(t);
            }
        }
        Self::json_ok(&json!({
            "plugins": local_plugins,
            "tools": all_tools,
            "declarative_dir": self.state.declarative_reloader.as_ref().map(|r| r.dir().to_string_lossy().to_string()),
        }))
    }

    #[tool(
        name = "recorder_session_start",
        description = "Start a Web-to-MCP network recording session targeting a web site URL.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn recorder_session_start(
        &self,
        Parameters(params): Parameters<RecorderSessionStartParams>,
    ) -> Result<CallToolResult, McpError> {
        let recorder = match params.session_id {
            Some(id) => NetworkRecorder::start_with_id(id, params.target_url.clone()),
            None => NetworkRecorder::start(params.target_url.clone()),
        };
        let session_id = recorder.session_id().to_string();
        if let Ok(mut guard) = self.state.recorders.write() {
            guard.insert(session_id.clone(), RecorderSlot::Active(recorder));
        }
        Self::json_ok(&json!({
            "session_id": session_id,
            "target_url": params.target_url,
            "status": "recording",
        }))
    }

    #[tool(
        name = "recorder_session_stop",
        description = "Stop a Web-to-MCP recording session, optionally ingesting HAR 1.2 JSON or CDP Network events.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn recorder_session_stop(
        &self,
        Parameters(params): Parameters<RecorderSessionStopParams>,
    ) -> Result<CallToolResult, McpError> {
        let slot = self
            .state
            .recorders
            .write()
            .ok()
            .and_then(|mut g| g.remove(&params.session_id));
        let Some(slot) = slot else {
            return Ok(Self::json_err(
                "recorder_session_not_found",
                format!("recorder session '{}' not found", params.session_id),
            ));
        };
        let session = match slot {
            RecorderSlot::Active(mut rec) => {
                for ev in &params.cdp_events {
                    rec.ingest_cdp_event(ev);
                }
                if let Some(har) = params.har_json.as_deref() {
                    if let Err(e) = rec.import_har(har) {
                        return Ok(Self::json_err("invalid_har", e.to_string()));
                    }
                }
                rec.stop()
            }
            RecorderSlot::Stopped(s) => s,
        };
        let summary = json!({
            "session_id": session.session_id,
            "status": "stopped",
            "exchange_count": session.exchanges.len(),
            "session_headers": session.session_headers,
        });
        if let Ok(mut guard) = self.state.recorders.write() {
            guard.insert(params.session_id, RecorderSlot::Stopped(session));
        }
        Self::json_ok(&summary)
    }

    #[tool(
        name = "recorder_export_template",
        description = "Refine a stopped Web-to-MCP recording session into an editable declarative YAML/JSON plugin manifest.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn recorder_export_template(
        &self,
        Parameters(params): Parameters<RecorderExportTemplateParams>,
    ) -> Result<CallToolResult, McpError> {
        let session = self
            .state
            .recorders
            .read()
            .ok()
            .and_then(|g| g.get(&params.session_id).cloned());
        let Some(slot) = session else {
            return Ok(Self::json_err(
                "recorder_session_not_found",
                format!("recorder session '{}' not found", params.session_id),
            ));
        };
        let snap = match slot {
            RecorderSlot::Active(r) => r.snapshot(),
            RecorderSlot::Stopped(s) => s,
        };
        let mut opts = RefineOptions::new(params.plugin_id, params.display_name);
        opts.custom_tool_name = params.custom_tool_name;
        let manifest = Refiner::refine(&snap, opts);
        let report = DeclarativeVerifier::validate_static(&manifest, &snap.captured_secret_values);
        let format = params.format.as_deref().unwrap_or("yaml");
        let rendered = if format.eq_ignore_ascii_case("json") {
            manifest.to_json_pretty()
        } else {
            manifest.to_yaml()
        };
        let Ok(template) = rendered else {
            return Ok(Self::json_err(
                "serialize_failed",
                "failed to serialize refined manifest",
            ));
        };
        Self::json_ok(&json!({
            "plugin_id": manifest.id,
            "format": format,
            "valid": report.valid,
            "errors": report.errors,
            "warnings": report.warnings,
            "template": template,
        }))
    }

    #[tool(
        name = "plugin_declarative_validate",
        description = "Validate a declarative YAML/JSON plugin manifest for schema, template variables, secret leakage, and optional dry-run rendering.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn plugin_declarative_validate(
        &self,
        Parameters(params): Parameters<DeclarativeValidateParams>,
    ) -> Result<CallToolResult, McpError> {
        let manifest = match DeclarativePluginManifest::from_str_auto(
            &params.manifest,
            params.format.as_deref(),
        ) {
            Ok(m) => m,
            Err(e) => return Ok(Self::json_err("invalid_manifest", e.to_string())),
        };
        let forbidden = BTreeSet::new();
        let report = match &params.sample_input {
            Some(sample) => {
                DeclarativeVerifier::validate_with_dry_run(&manifest, sample, &forbidden)
            }
            None => DeclarativeVerifier::validate_static(&manifest, &forbidden),
        };
        Self::json_ok(&report)
    }

    #[tool(
        name = "plugin_declarative_register",
        description = "Validate, optionally persist to the declarative plugin directory, and hot-register a YAML/JSON plugin manifest into the live control plane.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn plugin_declarative_register(
        &self,
        Parameters(params): Parameters<DeclarativeRegisterParams>,
    ) -> Result<CallToolResult, McpError> {
        let manifest = match DeclarativePluginManifest::from_str_auto(
            &params.manifest,
            params.format.as_deref(),
        ) {
            Ok(m) => m,
            Err(e) => return Ok(Self::json_err("invalid_manifest", e.to_string())),
        };
        let forbidden = BTreeSet::new();
        let report = DeclarativeVerifier::validate_static(&manifest, &forbidden);
        if !report.valid {
            return Ok(Self::json_err(
                "validation_failed",
                report.errors.join("; "),
            ));
        }

        let plugin_id = manifest.id.clone();
        let tool_names: Vec<String> = manifest
            .custom_tools
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let saved_path = if params.persist {
            if let Some(ref reloader) = self.state.declarative_reloader {
                match DeclarativeVerifier::save_and_register(&manifest, reloader, &forbidden) {
                    Ok(p) => Some(p.to_string_lossy().to_string()),
                    Err(e) => return Ok(Self::json_err("register_failed", e.to_string())),
                }
            } else {
                if let Err(e) = self
                    .state
                    .registry
                    .register_plugin(Arc::new(DeclarativePlugin::new(manifest)))
                {
                    return Ok(Self::json_err("register_failed", e.to_string()));
                }
                None
            }
        } else {
            if let Err(e) = self
                .state
                .registry
                .register_plugin(Arc::new(DeclarativePlugin::new(manifest)))
            {
                return Ok(Self::json_err("register_failed", e.to_string()));
            }
            None
        };

        Self::json_ok(&json!({
            "registered": true,
            "plugin_id": plugin_id,
            "tools": tool_names,
            "saved_path": saved_path,
        }))
    }

    #[tool(
        name = "plugin_declarative_reload",
        description = "Trigger an immediate hot reload of the configured declarative plugin directory.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    async fn plugin_declarative_reload(&self) -> Result<CallToolResult, McpError> {
        let Some(ref reloader) = self.state.declarative_reloader else {
            return Ok(Self::json_err(
                "declarative_dir_not_configured",
                "no declarative plugin directory configured on control plane",
            ));
        };
        match reloader.reload_now() {
            Ok(report) => Self::json_ok(&report),
            Err(e) => Ok(Self::json_err("reload_failed", e.to_string())),
        }
    }
}

fn default_kinds_for_platform(platform: &str) -> Vec<ContentKind> {
    match resolve_platform_alias(platform) {
        "douyin" => vec![ContentKind::Video, ContentKind::ImageText],
        "xiaohongshu" => vec![ContentKind::ImageText, ContentKind::Video],
        "baijiahao" => vec![
            ContentKind::Article,
            ContentKind::ImageText,
            ContentKind::Video,
        ],
        "wechat_mp" => vec![ContentKind::Article, ContentKind::ImageText],
        "wechat_channels" => vec![ContentKind::Video, ContentKind::ImageText],
        _ => vec![ContentKind::Article, ContentKind::ImageText],
    }
}

fn descriptor_to_mcp_tool(desc: ToolDescriptor) -> Tool {
    let schema = match desc.input_schema {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(serde_json::Map::new()),
    };
    Tool::new(desc.name, desc.description, schema)
}

impl ServerHandler for ContentMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "content-mcp-server",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Multi-platform Content Platform MCP & Web-to-MCP control plane supporting unified publishing, async auth sessions, reverse-WS execution nodes, dynamic declarative & external plugin tools, Web-to-MCP recording, and legacy douyin_* aliases.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut tools = self.tool_router.list_all();
        let mut seen: BTreeSet<String> = tools.iter().map(|t| t.name.to_string()).collect();

        for desc in self.state.registry.list_all_tools() {
            if seen.insert(desc.name.clone()) {
                tools.push(descriptor_to_mcp_tool(desc));
            }
        }
        for desc in self.state.hub.list_node_tools().await {
            if seen.insert(desc.name.clone()) {
                tools.push(descriptor_to_mcp_tool(desc));
            }
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // Legacy `douyin_*` alias forwarding.
        if let Some(alias) = resolve_legacy_tool_alias(&request.name) {
            request.name = alias.target_tool.into();
            if let Some(default_platform) = alias.default_platform {
                let args = request.arguments.get_or_insert_with(Default::default);
                args.entry("platform".to_string())
                    .or_insert_with(|| Value::String(default_platform.to_string()));
            }
        }

        if self.tool_router.get(&request.name).is_some() {
            let ctx = ToolCallContext::new(self, request, context);
            return self.tool_router.call(ctx).await;
        }

        let tool_name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());

        // Local registry plugin tool routing (declarative packs, external MCP plugins, built-in).
        if let Some(platform) = self.state.registry.find_platform_for_tool(&tool_name) {
            if let Some(plugin) = self.state.registry.get_plugin(&platform) {
                return match plugin.call_custom_tool(&tool_name, args).await {
                    Ok(val) => Self::json_ok(&val).map(Into::into),
                    Err(e) => Ok(Self::json_err("custom_tool_failed", e.to_string()).into()),
                };
            }
        }

        // Dynamic plugin custom tool routing through connected execution nodes.
        if let Some((node_id, platform)) = self.state.hub.find_node_for_tool(&tool_name).await {
            return match self
                .state
                .hub
                .dispatch_custom_tool(&node_id, &platform, &tool_name, args)
                .await
            {
                Ok(val) => Self::json_ok(&val).map(Into::into),
                Err(e) => Ok(Self::json_err("custom_tool_failed", e.to_string()).into()),
            };
        }

        Err(McpError::invalid_params(
            format!("unknown tool '{tool_name}'"),
            None,
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        if let Some(alias) = resolve_legacy_tool_alias(name) {
            return self.tool_router.get(alias.target_tool).cloned();
        }
        if let Some(t) = self.tool_router.get(name) {
            return Some(t.clone());
        }
        self.state
            .registry
            .list_all_tools()
            .into_iter()
            .find(|t| t.name == name)
            .map(descriptor_to_mcp_tool)
    }
}
