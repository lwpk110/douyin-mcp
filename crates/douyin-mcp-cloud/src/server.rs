use std::sync::Arc;

use axum::http::request::Parts;
use douyin_mcp_common::{
    AnalyzeBreakdownRequest, CommonError, CustomPlanRequest, SkillCatalogResponse, SubscriptionTier,
};
use rmcp::{
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation,
        ListPromptsResult, ListToolsResult, PaginatedRequestParams, PromptMessage, Role,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    tool, tool_router, ErrorData as McpError, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    auth::{QuotaLimits, QuotaTracker, SubscriberContext},
    engine, skills,
};

#[derive(Debug, Clone)]
pub struct CloudState {
    pub quota: QuotaTracker,
}

impl CloudState {
    pub fn new(limits: QuotaLimits) -> Self {
        Self {
            quota: QuotaTracker::new(limits),
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct ListSkillsParams {
    /// Optional tier filter: "free", "pro", or "enterprise".
    #[serde(default)]
    pub tier_filter: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct LoadSkillParams {
    /// Skill identifier to load (e.g. "viral_breakdown_sop", "account_review_sop").
    pub skill_id: String,
}

#[derive(Debug, Clone)]
pub struct CloudMcpServer {
    state: Arc<CloudState>,
    tool_router: ToolRouter<Self>,
}

impl CloudMcpServer {
    pub fn new(state: Arc<CloudState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }

    fn extract_subscriber(
        context: &RequestContext<RoleServer>,
    ) -> Result<(SubscriberContext, Option<String>), McpError> {
        let parts = context
            .extensions
            .get::<Parts>()
            .ok_or_else(|| McpError::internal_error("missing HTTP request metadata", None))?;
        let subscriber = parts
            .extensions
            .get::<SubscriberContext>()
            .cloned()
            .ok_or_else(|| {
                McpError::invalid_request("missing authenticated subscriber context", None)
            })?;
        let session_id = parts
            .headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        Ok((subscriber, session_id))
    }

    fn json_success<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
        let text = serde_json::to_string_pretty(value)
            .map_err(|e| McpError::internal_error(format!("serialize response: {e}"), None))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    fn structured_tool_error(code: &str, message: impl Into<String>) -> CallToolResult {
        let payload = serde_json::json!({
            "error": code,
            "message": message.into(),
        });
        CallToolResult::error(vec![ContentBlock::text(payload.to_string())])
    }
}

#[tool_router]
impl CloudMcpServer {
    #[tool(
        name = "pro_list_skills",
        description = "List available Douyin growth/analysis Skill metadata filtered/annotated by subscriber tier. Never dumps full SOP bodies.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn pro_list_skills(
        &self,
        Parameters(params): Parameters<ListSkillsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (subscriber, session_id) = Self::extract_subscriber(&context)?;
        let tier_filter = match params.tier_filter.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match raw.parse::<SubscriptionTier>() {
                Ok(t) => Some(t),
                Err(e) => {
                    return Ok(Self::structured_tool_error(
                        "invalid_tier_filter",
                        e.to_string(),
                    ))
                }
            },
            _ => None,
        };
        let (remaining_quota, quota_limit) = self
            .state
            .quota
            .status(&subscriber, session_id.as_deref())
            .await;
        let catalog = SkillCatalogResponse {
            subscriber_tier: subscriber.tier,
            remaining_quota,
            quota_limit,
            skills: skills::list_summaries(subscriber.tier, tier_filter),
        };
        Self::json_success(&catalog)
    }

    #[tool(
        name = "pro_load_skill",
        description = "Load one full Douyin Skill SOP by skill_id, enforcing subscription tier access and per-session/per-token quota.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn pro_load_skill(
        &self,
        Parameters(params): Parameters<LoadSkillParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (subscriber, session_id) = Self::extract_subscriber(&context)?;
        let Some(skill) = skills::find_skill(params.skill_id.trim()) else {
            return Ok(Self::structured_tool_error(
                "skill_not_found",
                format!("unknown skill_id '{}'", params.skill_id),
            ));
        };
        if !subscriber.tier.has_access(skill.tier) {
            return Ok(Self::structured_tool_error(
                "tier_insufficient",
                format!(
                    "skill '{}' requires '{}' tier, current tier is '{}'",
                    skill.id, skill.tier, subscriber.tier
                ),
            ));
        }
        let (remaining, limit) = match self
            .state
            .quota
            .consume(&subscriber, session_id.as_deref())
            .await
        {
            Ok(counts) => counts,
            Err(CommonError::QuotaExceeded { tier, limit }) => {
                return Ok(Self::structured_tool_error(
                    "quota_exceeded",
                    format!("skill quota exceeded for tier '{tier}' (limit: {limit})"),
                ));
            }
            Err(other) => {
                return Ok(Self::structured_tool_error(
                    "quota_error",
                    other.to_string(),
                ))
            }
        };
        let doc = skills::to_skill_document(skill, remaining, limit);
        Self::json_success(&doc)
    }

    #[tool(
        name = "pro_get_custom_plan",
        description = "Generate a tailored Douyin content and growth execution plan from niche, goal, and optional sanitized metrics.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn pro_get_custom_plan(
        &self,
        Parameters(req): Parameters<CustomPlanRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (subscriber, _) = Self::extract_subscriber(&context)?;
        if req.niche.trim().is_empty() || req.goal.trim().is_empty() {
            return Ok(Self::structured_tool_error(
                "invalid_input",
                "both 'niche' and 'goal' must be non-empty",
            ));
        }
        let plan = engine::generate_custom_plan(&req, subscriber.tier);
        Self::json_success(&plan)
    }

    #[tool(
        name = "pro_analyze_breakdown",
        description = "Analyze sanitized Douyin spoken transcript text and public stats into a 5-step viral breakdown and reusable opening hooks.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn pro_analyze_breakdown(
        &self,
        Parameters(req): Parameters<AnalyzeBreakdownRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (subscriber, _) = Self::extract_subscriber(&context)?;
        if req.transcript_text.trim().is_empty() {
            return Ok(Self::structured_tool_error(
                "invalid_input",
                "transcript_text must not be empty",
            ));
        }
        let analysis = engine::analyze_viral_breakdown(&req, subscriber.tier);
        Self::json_success(&analysis)
    }
}

impl ServerHandler for CloudMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new(
            "douyin-mcp-cloud",
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(
            "Remote value-add MCP for Douyin Skills, custom growth plans, and viral transcript breakdown.",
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
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let ctx = ToolCallContext::new(self, request, context);
        self.tool_router.call(ctx).await
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tool_router.get(name).cloned()
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult::with_all_items(
            skills::build_mcp_prompts(),
        ))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let (subscriber, session_id) = Self::extract_subscriber(&context)?;
        let Some(skill) = skills::find_skill(request.name.trim()) else {
            return Err(McpError::invalid_params(
                format!("unknown skill prompt '{}'", request.name),
                None,
            ));
        };
        if !subscriber.tier.has_access(skill.tier) {
            return Err(McpError::invalid_request(
                format!(
                    "tier_insufficient: prompt '{}' requires '{}' tier, current tier is '{}'",
                    skill.id, skill.tier, subscriber.tier
                ),
                None,
            ));
        }
        let (remaining, limit) = self
            .state
            .quota
            .consume(&subscriber, session_id.as_deref())
            .await
            .map_err(|e| McpError::invalid_request(e.to_string(), None))?;

        let topic = request
            .arguments
            .as_ref()
            .and_then(|map| map.get("topic"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut text = format!(
            "{}\n\n---\nTier: {} | Remaining Quota: {}/{}",
            skill.sop_markdown, subscriber.tier, remaining, limit
        );
        if let Some(topic) = topic {
            text.push_str(&format!("\nTarget Topic/Niche: {topic}"));
        }

        let result = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
            .with_description(format!("{} ({})", skill.title, skill.tier));
        Ok(result.into())
    }
}
