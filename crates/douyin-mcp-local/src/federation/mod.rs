use std::sync::Arc;
use std::time::Duration;

use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, ClientConfig, GetPromptRequestParams,
        GetPromptResponse, Prompt, Tool,
    },
    service::RunningService,
    transport::{
        streamable_http_client::StreamableHttpClientTransportConfig, StreamableHttpClientTransport,
    },
    ErrorData as McpError, RoleClient, ServiceExt,
};
use serde::{Deserialize, Serialize};

use crate::tls::ensure_rustls_provider;

/// Runtime status of the optional remote cloud MCP federation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationStatus {
    pub enabled: bool,
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_url: Option<String>,
    pub remote_tool_count: usize,
    pub remote_prompt_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Privacy-isolated federated client connecting to `douyin-mcp-cloud`.
/// Structurally holds NO CLI runner, NO auth directory paths, and NO local Douyin tokens.
pub struct CloudFederation {
    status: FederationStatus,
    session: Option<Arc<RemoteCloudSession>>,
    call_timeout: Duration,
}

struct RemoteCloudSession {
    client: RunningService<RoleClient, ClientConfig>,
    tools: Vec<Tool>,
    prompts: Vec<Prompt>,
}

impl CloudFederation {
    /// Attempt to connect to `douyin-mcp-cloud` within `connect_timeout` (default 3s).
    /// Any missing config, 401 auth failure, network error, or timeout gracefully degrades
    /// without failing local server startup.
    pub async fn connect(
        cloud_url: Option<&str>,
        cloud_token: Option<&str>,
        connect_timeout: Duration,
    ) -> Self {
        let Some(url) = cloud_url.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::disabled(None, "DOUYIN_PRO_URL / --cloud-url not configured");
        };
        let Some(raw_token) = cloud_token.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::disabled(
                Some(url.to_string()),
                "DOUYIN_PRO_TOKEN / --cloud-token not configured",
            );
        };

        let bare_token = raw_token
            .strip_prefix("Bearer ")
            .or_else(|| raw_token.strip_prefix("bearer "))
            .map(str::trim)
            .unwrap_or(raw_token);

        if bare_token.is_empty() {
            return Self::disabled(Some(url.to_string()), "cloud token is empty");
        }

        ensure_rustls_provider();

        let connect_fut = async {
            let config = StreamableHttpClientTransportConfig::with_uri(url)
                .auth_header(bare_token.to_string());
            let transport = StreamableHttpClientTransport::from_config(config);
            let client = ClientConfig::default()
                .serve(transport)
                .await
                .map_err(|e| format!("cloud handshake failed: {e}"))?;

            let tools = client
                .list_all_tools()
                .await
                .map_err(|e| format!("cloud tools/list failed: {e}"))?;

            let prompts = client.list_all_prompts().await.unwrap_or_default();

            Ok::<RemoteCloudSession, String>(RemoteCloudSession {
                client,
                tools,
                prompts,
            })
        };

        match tokio::time::timeout(connect_timeout, connect_fut).await {
            Ok(Ok(session)) => {
                let tool_count = session.tools.len();
                let prompt_count = session.prompts.len();
                tracing::info!(
                    cloud_url = url,
                    remote_tools = tool_count,
                    remote_prompts = prompt_count,
                    "connected to douyin-mcp-cloud federation"
                );
                Self {
                    status: FederationStatus {
                        enabled: true,
                        connected: true,
                        cloud_url: Some(url.to_string()),
                        remote_tool_count: tool_count,
                        remote_prompt_count: prompt_count,
                        reason: None,
                    },
                    session: Some(Arc::new(session)),
                    call_timeout: Duration::from_secs(15),
                }
            }
            Ok(Err(reason)) => {
                tracing::warn!(cloud_url = url, reason = %reason, "cloud federation degraded");
                Self::degraded(Some(url.to_string()), reason)
            }
            Err(_) => {
                let reason = format!(
                    "cloud connection timed out after {}ms",
                    connect_timeout.as_millis()
                );
                tracing::warn!(cloud_url = url, reason = %reason, "cloud federation degraded");
                Self::degraded(Some(url.to_string()), reason)
            }
        }
    }

    fn disabled(cloud_url: Option<String>, reason: &str) -> Self {
        Self {
            status: FederationStatus {
                enabled: false,
                connected: false,
                cloud_url,
                remote_tool_count: 0,
                remote_prompt_count: 0,
                reason: Some(reason.to_string()),
            },
            session: None,
            call_timeout: Duration::from_secs(15),
        }
    }

    fn degraded(cloud_url: Option<String>, reason: String) -> Self {
        Self {
            status: FederationStatus {
                enabled: true,
                connected: false,
                cloud_url,
                remote_tool_count: 0,
                remote_prompt_count: 0,
                reason: Some(reason),
            },
            session: None,
            call_timeout: Duration::from_secs(15),
        }
    }

    pub fn status(&self) -> &FederationStatus {
        &self.status
    }

    pub fn remote_tools(&self) -> &[Tool] {
        self.session
            .as_ref()
            .map(|s| s.tools.as_slice())
            .unwrap_or(&[])
    }

    pub fn remote_prompts(&self) -> &[Prompt] {
        self.session
            .as_ref()
            .map(|s| s.prompts.as_slice())
            .unwrap_or(&[])
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.remote_tools().iter().any(|t| t.name == name)
    }

    pub fn get_tool(&self, name: &str) -> Option<Tool> {
        self.remote_tools().iter().find(|t| t.name == name).cloned()
    }

    pub fn has_prompt(&self, name: &str) -> bool {
        self.remote_prompts().iter().any(|p| p.name == name)
    }

    pub async fn call_tool(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, McpError> {
        let Some(session) = &self.session else {
            return Err(McpError::invalid_params(
                format!("remote cloud tool '{}' unavailable", params.name),
                None,
            ));
        };
        let result = tokio::time::timeout(self.call_timeout, session.client.call_tool(params))
            .await
            .map_err(|_| McpError::internal_error("cloud tool call timed out", None))?
            .map_err(|e| McpError::internal_error(format!("cloud tool call failed: {e}"), None))?;
        Ok(CallToolResponse::from(result))
    }

    pub async fn get_prompt(
        &self,
        params: GetPromptRequestParams,
    ) -> Result<GetPromptResponse, McpError> {
        let Some(session) = &self.session else {
            return Err(McpError::invalid_params(
                format!("remote cloud prompt '{}' unavailable", params.name),
                None,
            ));
        };
        let result = tokio::time::timeout(self.call_timeout, session.client.get_prompt(params))
            .await
            .map_err(|_| McpError::internal_error("cloud prompt request timed out", None))?
            .map_err(|e| {
                McpError::invalid_request(format!("cloud get_prompt failed: {e}"), None)
            })?;
        Ok(GetPromptResponse::from(result))
    }

    pub async fn shutdown(&self) {
        if let Some(session) = &self.session {
            session.client.cancellation_token().cancel();
        }
    }
}
