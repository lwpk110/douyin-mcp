use std::sync::Arc;

use axum::http::request::Parts;
use chrono::Utc;
use content_mcp_core::{
    resolve_legacy_tool_alias, ContentKind, ContentPublishRequest, ExecutionTier, MediaRef,
    PluginRegistry, PublishMode, PublishTaskRecord, PublishTaskStatus,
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

/// Shared control-plane state passed into HTTP middleware and MCP handlers.
#[derive(Clone)]
pub struct ControlPlaneState {
    pub storage: Arc<dyn Storage>,
    pub hub: NodeHub,
    pub registry: PluginRegistry,
    pub node_token: String,
    pub default_tenant_id: String,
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
        let platforms = self.state.registry.list_descriptors();
        let nodes = self.state.storage.list_nodes().await.unwrap_or_default();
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
        let existing = self
            .state
            .storage
            .get_account(&tenant_id, &params.account_id, &params.platform)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let preferred_node = params
            .node_id
            .as_deref()
            .or_else(|| existing.as_ref().map(|a| a.node_id.as_str()));

        let node_id = match self
            .state
            .hub
            .select_node(&params.platform, preferred_node)
            .await
        {
            Ok(id) => id,
            Err(e) => return Ok(Self::json_err("node_unavailable", e.to_string())),
        };

        let _ = self
            .state
            .storage
            .bind_account(&tenant_id, &params.account_id, &params.platform, &node_id)
            .await;

        let lock = self
            .state
            .hub
            .account_lock(&tenant_id, &params.platform, &params.account_id);
        let _guard = lock.lock().await;

        let auth_session_id = Uuid::new_v4().to_string();
        match self
            .state
            .hub
            .dispatch_auth_start(
                &node_id,
                &tenant_id,
                &params.account_id,
                &params.platform,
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
            .get_account(&tenant_id, &params.account_id, &params.platform)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
            .map(|a| a.node_id);

        let node_id = match self
            .state
            .hub
            .select_node(&params.platform, bound_node.as_deref())
            .await
        {
            Ok(id) => id,
            Err(e) => return Ok(Self::json_err("node_unavailable", e.to_string())),
        };

        if bound_node.is_none() {
            let _ = self
                .state
                .storage
                .bind_account(&tenant_id, &params.account_id, &params.platform, &node_id)
                .await;
        }

        let task_id = Uuid::new_v4().to_string();
        let req = ContentPublishRequest {
            tenant_id: tenant_id.clone(),
            account_id: params.account_id.clone(),
            platform: params.platform.clone(),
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
            platform: params.platform.clone(),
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
            .account_lock(&tenant_id, &params.platform, &params.account_id);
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
}

impl ServerHandler for ContentMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "content-mcp-server",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Multi-platform Content Platform MCP & Web-to-MCP control plane supporting unified publishing, async auth sessions, reverse-WS execution nodes, dynamic plugin tools, and legacy douyin_* aliases.",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.tool_router.list_all()))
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

        // Dynamic plugin custom tool routing through connected execution nodes.
        let tool_name = request.name.to_string();
        if let Some((node_id, platform)) = self.state.hub.find_node_for_tool(&tool_name).await {
            let args = Value::Object(request.arguments.unwrap_or_default());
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
        self.tool_router.get(name).cloned()
    }
}
