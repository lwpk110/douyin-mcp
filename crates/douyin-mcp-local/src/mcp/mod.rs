use std::path::PathBuf;
use std::sync::Arc;

use douyin_mcp_common::CapabilityMatrix;
use rmcp::{
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, Implementation, ListPromptsResult,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
        ServerConfig, Tool,
    },
    service::RequestContext,
    tool, tool_router, ErrorData as McpError, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    auth::AuthManager,
    cli::CliRunner,
    federation::CloudFederation,
    guard::{validate_write_command, WriteGuard, WriteMode},
    services::{
        breakdown::local_video_breakdown,
        share_link::resolve_share_link,
        snapshot::{capture_snapshot, diff_snapshots, latest_snapshot_meta},
        time::TimeInput,
        video::{fetch_user_favorites, fetch_video_list, fetch_video_text},
    },
};

const CAPABILITIES_URI: &str = "douyin://capabilities";
const SNAPSHOTS_LATEST_URI: &str = "douyin://snapshots/latest";

const NON_READ_ONLY_TOOLS: &[&str] = &["douyin_auth_logout", "douyin_write_action"];

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct VideoListParams {
    /// Start time filter (ISO-8601 string or Unix seconds); converted to milliseconds for CLI.
    #[serde(default)]
    pub min_time: Option<TimeInput>,
    /// End time filter (ISO-8601 string or Unix seconds); converted to milliseconds for CLI (takes precedence over cursor).
    #[serde(default)]
    pub max_time: Option<TimeInput>,
    /// Previous page Cursor (millisecond timestamp) forwarded as `--max-time` when `max_time` is omitted.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Maximum results per page (clamped to CLI supported range 1-30).
    #[serde(default)]
    pub count: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct VideoTextParams {
    /// Canonical numeric Douyin video item_id passed via `video text --video-id`.
    pub item_id: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct UserFavoritesParams {
    /// Start time filter (ISO-8601 string or Unix seconds); converted to microseconds for CLI.
    #[serde(default)]
    pub min_time: Option<TimeInput>,
    /// End time filter (ISO-8601 string or Unix seconds); converted to microseconds for CLI (takes precedence over cursor).
    #[serde(default)]
    pub max_time: Option<TimeInput>,
    /// Previous page Cursor (microsecond timestamp) forwarded as `--max-time` when `max_time` is omitted.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Maximum results per page (clamped to CLI supported range 1-30).
    #[serde(default)]
    pub count: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ShareLinkParams {
    /// Douyin share copy text, short URL (v.douyin.com/...), canonical URL, or numeric item_id.
    pub input: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct VideoBreakdownParams {
    /// Douyin share copy text, short URL, canonical URL, or numeric item_id.
    pub input: String,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct SnapshotCaptureParams {
    /// Previous page Cursor (millisecond timestamp) forwarded as `--max-time`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Maximum results per page (clamped to CLI supported range 1-30).
    #[serde(default)]
    pub count: Option<u32>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct SnapshotDiffParams {
    /// Optional baseline snapshot_id (defaults to previous captured snapshot).
    #[serde(default)]
    pub baseline_snapshot_id: Option<String>,
    /// Optional current snapshot_id (defaults to latest captured snapshot).
    #[serde(default)]
    pub current_snapshot_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WriteActionParams {
    /// Write subcommand parts (currently supports ["publish", "create"]).
    pub command: Vec<String>,
    /// JSON payload written as BOM-free UTF-8 `--data @FILE`.
    pub payload: Value,
    /// Two-phase guard mode: "preview" (default, --dry-run) or "execute" (--yes with confirm_token).
    #[serde(default = "default_preview_mode")]
    pub mode: WriteMode,
    /// Single-use confirm_token obtained from mode="preview".
    #[serde(default)]
    pub confirm_token: Option<String>,
}

fn default_preview_mode() -> WriteMode {
    WriteMode::Preview
}

#[derive(Clone)]
pub struct LocalMcpServer {
    runner: Arc<CliRunner>,
    auth: Arc<AuthManager>,
    write_guard: Arc<WriteGuard>,
    federation: Arc<CloudFederation>,
    capabilities: CapabilityMatrix,
    data_dir: PathBuf,
    read_only: bool,
    tool_router: ToolRouter<Self>,
}

impl LocalMcpServer {
    pub fn new(
        runner: Arc<CliRunner>,
        auth: Arc<AuthManager>,
        write_guard: Arc<WriteGuard>,
        federation: Arc<CloudFederation>,
        capabilities: CapabilityMatrix,
        data_dir: PathBuf,
        read_only: bool,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        if read_only {
            for name in NON_READ_ONLY_TOOLS {
                tool_router.disable_route(*name);
            }
        }
        if !capabilities.supports_write_commands {
            tool_router.remove_route("douyin_write_action");
        }

        Self {
            runner,
            auth,
            write_guard,
            federation,
            capabilities,
            data_dir,
            read_only,
            tool_router,
        }
    }

    fn json_ok<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
        let text = serde_json::to_string_pretty(value)
            .map_err(|e| McpError::internal_error(format!("serialize JSON: {e}"), None))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    fn tool_err(code: &str, message: impl Into<String>) -> CallToolResult {
        let payload = serde_json::json!({
            "error": code,
            "message": message.into(),
        });
        CallToolResult::error(vec![ContentBlock::text(payload.to_string())])
    }
}

#[tool_router]
impl LocalMcpServer {
    #[tool(
        name = "douyin_status",
        description = "Inspect local douyin-open-cli version, capability matrix, sanitized auth status, profile warning, and cloud federation state.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn douyin_status(&self) -> Result<CallToolResult, McpError> {
        let auth_status = match self.auth.status().await {
            Ok(summary) => serde_json::to_value(summary).unwrap_or(Value::Null),
            Err(err) => serde_json::json!({
                "authenticated": false,
                "status": "error",
                "error": err.to_string(),
            }),
        };

        let payload = serde_json::json!({
            "cli_version": self.capabilities.cli_version,
            "cli_path": self.capabilities.cli_path,
            "cli_source": self.runner.cli_source(),
            "read_only": self.read_only,
            "profile": self.runner.profile(),
            "credential_storage": if self.runner.profile().is_some() {
                "profile_auth_dir"
            } else {
                "os_native_encrypted_store"
            },
            "profile_warning": self.runner.profile_warning(),
            "capabilities": self.capabilities,
            "auth": auth_status,
            "federation": self.federation.status(),
        });
        Self::json_ok(&payload)
    }

    #[tool(
        name = "douyin_auth_login",
        description = "Start dual-channel Douyin QR login (returns MCP ImageContent PNG + ephemeral localhost QR URL + official CLI guide link).",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_auth_login(&self) -> Result<CallToolResult, McpError> {
        match self.auth.login().await {
            Ok(mut outcome) => {
                let png_b64 = outcome.qr_png_base64.take();
                let summary_text = serde_json::to_string_pretty(&outcome)
                    .map_err(|e| McpError::internal_error(format!("serialize login: {e}"), None))?;

                let mut blocks = Vec::new();
                if let Some(b64) = png_b64 {
                    blocks.push(ContentBlock::image(b64, "image/png"));
                }
                blocks.push(ContentBlock::text(summary_text));
                Ok(CallToolResult::success(blocks))
            }
            Err(err) => Ok(Self::tool_err("auth_login_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_auth_complete",
        description = "Check pending QR login completion once under the shared auth polling mutex; stops ephemeral QR HTTP server when completed.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_auth_complete(&self) -> Result<CallToolResult, McpError> {
        match self.auth.complete().await {
            Ok(summary) => Self::json_ok(&summary),
            Err(err) => Ok(Self::tool_err("auth_complete_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_auth_logout",
        description = "Log out of the current local Douyin CLI session (hidden when --read-only is enabled).",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn douyin_auth_logout(&self) -> Result<CallToolResult, McpError> {
        match self.auth.logout().await {
            Ok(val) => Self::json_ok(&val),
            Err(err) => Ok(Self::tool_err("auth_logout_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_video_list",
        description = "List creator videos via douyin-open-cli (count 1-30), converting ISO-8601 or Unix second min_time/max_time into milliseconds and mapping cursor to --max-time pagination.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_video_list(
        &self,
        Parameters(params): Parameters<VideoListParams>,
    ) -> Result<CallToolResult, McpError> {
        match fetch_video_list(
            &self.runner,
            params.min_time.as_ref(),
            params.max_time.as_ref(),
            params.cursor.as_deref(),
            params.count,
        )
        .await
        {
            Ok(res) => Self::json_ok(&res),
            Err(err) => Ok(Self::tool_err("video_list_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_video_text",
        description = "Fetch transcript text via video text --video-id, mapping err_no=28001007 to transcript_status='restricted' (self-only) or 'missing' while preserving log_id.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_video_text(
        &self,
        Parameters(params): Parameters<VideoTextParams>,
    ) -> Result<CallToolResult, McpError> {
        match fetch_video_text(&self.runner, &params.item_id).await {
            Ok(res) => Self::json_ok(&res),
            Err(err) => Ok(Self::tool_err("video_text_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_user_favorites",
        description = "Fetch user's public favorites (count 1-30), converting ISO-8601 or Unix second timestamps into microseconds, mapping cursor to --max-time pagination, and reporting filtered_count/filtered_reasons.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_user_favorites(
        &self,
        Parameters(params): Parameters<UserFavoritesParams>,
    ) -> Result<CallToolResult, McpError> {
        match fetch_user_favorites(
            &self.runner,
            params.min_time.as_ref(),
            params.max_time.as_ref(),
            params.cursor.as_deref(),
            params.count,
        )
        .await
        {
            Ok(res) => Self::json_ok(&res),
            Err(err) => Ok(Self::tool_err("user_favorites_failed", err.to_string())),
        }
    }

    #[tool(
        name = "douyin_resolve_share_link",
        description = "Extract short/canonical Douyin URL from share copy text and resolve redirect Location via non-redirecting HTTP HEAD to canonical item_id.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_resolve_share_link(
        &self,
        Parameters(params): Parameters<ShareLinkParams>,
    ) -> Result<CallToolResult, McpError> {
        match resolve_share_link(&params.input).await {
            Ok(resolved) => Self::json_ok(&resolved),
            Err(err) => Ok(Self::tool_err(
                "share_link_resolution_failed",
                err.to_string(),
            )),
        }
    }

    #[tool(
        name = "douyin_video_breakdown",
        description = "Resolve share copy/link or item_id, fetch video transcript via video text --video-id (mapping err_no=28001007 to 'restricted' or 'missing'), split clean spoken text from embedded frame URLs, and compute effective char count.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_video_breakdown(
        &self,
        Parameters(params): Parameters<VideoBreakdownParams>,
    ) -> Result<CallToolResult, McpError> {
        match local_video_breakdown(&self.runner, &params.input).await {
            Ok(res) => Self::json_ok(&res),
            Err(err) => Ok(Self::tool_err("video_breakdown_failed", err)),
        }
    }

    #[tool(
        name = "douyin_snapshot_capture",
        description = "Capture sanitized video engagement metrics into local JSON/JSONL snapshots (never stores tokens or secrets).",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn douyin_snapshot_capture(
        &self,
        Parameters(params): Parameters<SnapshotCaptureParams>,
    ) -> Result<CallToolResult, McpError> {
        match capture_snapshot(
            &self.runner,
            &self.data_dir,
            params.cursor.as_deref(),
            params.count,
        )
        .await
        {
            Ok(record) => Self::json_ok(&record),
            Err(err) => Ok(Self::tool_err("snapshot_capture_failed", err)),
        }
    }

    #[tool(
        name = "douyin_snapshot_diff",
        description = "Compare two local snapshots and compute per-video engagement deltas plus newly published or surging works.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn douyin_snapshot_diff(
        &self,
        Parameters(params): Parameters<SnapshotDiffParams>,
    ) -> Result<CallToolResult, McpError> {
        match diff_snapshots(
            &self.data_dir,
            params.baseline_snapshot_id.as_deref(),
            params.current_snapshot_id.as_deref(),
        )
        .await
        {
            Ok(diff) => Self::json_ok(&diff),
            Err(err) => Ok(Self::tool_err("snapshot_diff_failed", err)),
        }
    }

    #[tool(
        name = "douyin_write_action",
        description = "Guarded CLI write action requiring mode='preview' (--dry-run) to mint a single-use confirm_token before mode='execute' (--yes).",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn douyin_write_action(
        &self,
        Parameters(params): Parameters<WriteActionParams>,
    ) -> Result<CallToolResult, McpError> {
        let cmd_refs: Vec<&str> = params.command.iter().map(String::as_str).collect();
        if let Err(err) = validate_write_command(&cmd_refs) {
            return Ok(Self::tool_err("invalid_command", err.to_string()));
        }
        match self
            .write_guard
            .handle_write_command(
                &cmd_refs,
                &params.payload,
                params.mode,
                params.confirm_token.as_deref(),
            )
            .await
        {
            Ok(outcome) => Self::json_ok(&outcome),
            Err(err) => Ok(Self::tool_err("write_guard_rejected", err.to_string())),
        }
    }
}

impl ServerHandler for LocalMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "douyin-mcp-local",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(
            "Local Douyin official CLI MCP bridge with federated cloud value-add skills & plans.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let mut tools = self.tool_router.list_all();
        for remote_tool in self.federation.remote_tools() {
            if !self.tool_router.has_route(remote_tool.name.as_ref()) {
                tools.push(remote_tool.clone());
            }
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let tool_name = request.name.as_ref();
        if self.read_only && NON_READ_ONLY_TOOLS.contains(&tool_name) {
            return Err(McpError::invalid_params(
                format!("tool '{tool_name}' is disabled in --read-only mode"),
                None,
            ));
        }
        if self.tool_router.has_route(tool_name) {
            let ctx = ToolCallContext::new(self, request, context);
            return self.tool_router.call(ctx).await;
        }
        if self.federation.has_tool(tool_name) {
            return self.federation.call_tool(request).await;
        }
        Err(McpError::invalid_params(
            format!("tool '{tool_name}' not found"),
            None,
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        if self.read_only && NON_READ_ONLY_TOOLS.contains(&name) {
            return None;
        }
        self.tool_router
            .get(name)
            .cloned()
            .or_else(|| self.federation.get_tool(name))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult::with_all_items(
            self.federation.remote_prompts().to_vec(),
        ))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        if self.federation.has_prompt(request.name.as_str()) {
            return self.federation.get_prompt(request).await;
        }
        Err(McpError::invalid_params(
            format!("prompt '{}' not found", request.name),
            None,
        ))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let resources = vec![
            Resource::new(CAPABILITIES_URI, "Douyin CLI Capabilities")
                .with_description(
                    "Probed douyin-open-cli capability matrix, version, profile, read-only & cloud federation status.",
                )
                .with_mime_type("application/json"),
            Resource::new(SNAPSHOTS_LATEST_URI, "Latest Captured Snapshot")
                .with_description("Summary metadata of the latest locally captured Douyin snapshot.")
                .with_mime_type("application/json"),
        ];
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        match request.uri.as_str() {
            CAPABILITIES_URI => {
                let payload = serde_json::json!({
                    "cli_source": self.runner.cli_source(),
                    "profile": self.runner.profile(),
                    "profile_warning": self.runner.profile_warning(),
                    "read_only": self.read_only,
                    "capabilities": self.capabilities,
                    "federation": self.federation.status(),
                });
                let text = serde_json::to_string_pretty(&payload)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                Ok(
                    ReadResourceResult::new(vec![ResourceContents::text(text, CAPABILITIES_URI)
                        .with_mime_type("application/json")])
                    .into(),
                )
            }
            SNAPSHOTS_LATEST_URI => {
                let meta = latest_snapshot_meta(&self.data_dir)
                    .await
                    .map_err(|e| McpError::internal_error(e, None))?;
                let payload = match meta {
                    Some(m) => serde_json::json!({ "available": true, "latest": m }),
                    None => serde_json::json!({ "available": false, "latest": null }),
                };
                let text = serde_json::to_string_pretty(&payload)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                Ok(ReadResourceResult::new(vec![ResourceContents::text(
                    text,
                    SNAPSHOTS_LATEST_URI,
                )
                .with_mime_type("application/json")])
                .into())
            }
            other => Err(McpError::resource_not_found(
                format!("unknown resource URI '{other}'"),
                None,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn douyin_write_action_rejects_disallowed_and_flag_injected_commands() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(
            CliRunner::new(
                dir.path().join("nonexistent-cli"),
                "test",
                None,
                dir.path(),
                Duration::from_millis(500),
            )
            .unwrap(),
        );
        let auth = Arc::new(AuthManager::new(runner.clone(), true));
        let write_guard = Arc::new(WriteGuard::new(runner.clone(), false));
        let federation =
            Arc::new(CloudFederation::connect(None, None, Duration::from_millis(100)).await);
        let capabilities = CapabilityMatrix {
            cli_version: "1.0.12".to_string(),
            cli_path: dir.path().join("nonexistent-cli").display().to_string(),
            auth_login: true,
            auth_status: true,
            auth_logout: true,
            video_list: true,
            video_text: true,
            user_favorites: true,
            supports_write_commands: true,
            discovered_commands: vec!["publish create".to_string()],
        };
        let server = LocalMcpServer::new(
            runner,
            auth,
            write_guard,
            federation,
            capabilities,
            dir.path().to_path_buf(),
            false,
        );

        let rejected = [
            vec!["publish".into(), "create".into(), "--debug-unsafe".into()],
            vec!["publish".into(), "create".into(), "--yes".into()],
            vec!["auth".into(), "logout".into()],
        ];

        for command in rejected {
            for mode in [WriteMode::Preview, WriteMode::Execute] {
                let res = server
                    .douyin_write_action(Parameters(WriteActionParams {
                        command: command.clone(),
                        payload: serde_json::json!({ "title": "test" }),
                        mode,
                        confirm_token: Some("wct_dummy".to_string()),
                    }))
                    .await
                    .unwrap();
                assert_eq!(res.is_error, Some(true), "expected error for {command:?}");
                let text = res
                    .content
                    .first()
                    .and_then(|c| c.as_text())
                    .map(|t| t.text.as_str())
                    .unwrap_or("");
                assert!(
                    text.contains("invalid_command"),
                    "expected invalid_command in '{text}'"
                );
            }
        }
    }
}
