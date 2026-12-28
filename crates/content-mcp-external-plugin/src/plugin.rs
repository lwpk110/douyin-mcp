use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use content_mcp_core::{
    AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest, ContentPublishResult,
    CoreError, CoreResult, ExecutionTier, PlatformDescriptor, PlatformPlugin, PluginKind,
    PluginRegistry, ToolDescriptor,
};
use serde_json::{json, Value};

use crate::client::{DiscoveredTool, ExternalMcpClient, HttpMcpClient, StdioMcpClient};
use crate::config::{ExternalPluginEntry, ExternalPluginsConfig, ExternalTransportConfig};

/// `PlatformPlugin` adapter wrapping an out-of-process external MCP server.
///
/// Discovered tools are exposed under `<prefix>__<tool_name>` and routed transparently
/// back to the external MCP plugin with normalized errors and redacted logging.
pub struct ExternalMcpPlugin {
    entry: ExternalPluginEntry,
    client: Arc<dyn ExternalMcpClient>,
    /// exposed_tool_name -> remote_tool_name
    tool_map: Arc<RwLock<BTreeMap<String, String>>>,
    tools: Arc<RwLock<Vec<ToolDescriptor>>>,
}

impl ExternalMcpPlugin {
    pub fn new(entry: ExternalPluginEntry, client: Arc<dyn ExternalMcpClient>) -> Self {
        Self {
            entry,
            client,
            tool_map: Arc::new(RwLock::new(BTreeMap::new())),
            tools: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn from_entry(entry: ExternalPluginEntry) -> CoreResult<Self> {
        entry.validate()?;
        let timeout = Duration::from_secs(entry.timeout_secs.max(1));
        let client: Arc<dyn ExternalMcpClient> = match &entry.transport {
            ExternalTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Arc::new(StdioMcpClient::new(
                entry.id.clone(),
                command.clone(),
                args.clone(),
                env.clone(),
                cwd.clone(),
                timeout,
                entry.auto_restart,
            )),
            ExternalTransportConfig::StreamableHttp { url, headers } => Arc::new(
                HttpMcpClient::new(entry.id.clone(), url.clone(), headers.clone(), timeout),
            ),
        };
        Ok(Self::new(entry, client))
    }

    /// Discover remote tools via `tools/list` and cache their namespaced descriptors.
    pub async fn refresh_tools(&self) -> CoreResult<Vec<ToolDescriptor>> {
        let discovered: Vec<DiscoveredTool> = self.client.list_tools().await?;
        let prefix = self.entry.effective_prefix();
        let mut next_map = BTreeMap::new();
        let mut next_tools = Vec::with_capacity(discovered.len());

        for t in discovered {
            let exposed = format!("{prefix}__{}", t.name);
            next_map.insert(exposed.clone(), t.name);
            next_tools.push(ToolDescriptor {
                name: exposed,
                platform: self.entry.id.clone(),
                description: format!("[external:{}] {}", self.entry.display_name, t.description),
                input_schema: t.input_schema,
                read_only: false,
                min_tier: ExecutionTier::L1Official,
            });
        }

        if let Ok(mut guard) = self.tool_map.write() {
            *guard = next_map;
        }
        if let Ok(mut guard) = self.tools.write() {
            *guard = next_tools.clone();
        }
        Ok(next_tools)
    }

    pub async fn shutdown(&self) -> CoreResult<()> {
        self.client.shutdown().await
    }
}

#[async_trait]
impl PlatformPlugin for ExternalMcpPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        let tools = self.tools.read().map(|g| g.clone()).unwrap_or_default();
        PlatformDescriptor {
            id: self.entry.id.clone(),
            display_name: self.entry.display_name.clone(),
            kind: PluginKind::ExternalMcp,
            supported_kinds: if self.entry.supported_content_kinds.is_empty() {
                vec![ContentKind::Article]
            } else {
                self.entry.supported_content_kinds.clone()
            },
            supported_tiers: vec![ExecutionTier::L1Official, ExecutionTier::L2NetworkProtocol],
            supports_draft: false,
            supports_schedule: false,
            tools,
        }
    }

    async fn start_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        node_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let now = Utc::now();
        Ok(AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: self.entry.id.clone(),
            node_id: node_id.to_string(),
            status: AuthSessionStatus::Authenticated,
            qr_image_base64: None,
            novnc_url: None,
            message: Some("external MCP plugin delegates authentication externally".into()),
            created_at: now,
            updated_at: now,
        })
    }

    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo> {
        let now = Utc::now();
        Ok(AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: String::new(),
            account_id: String::new(),
            platform: self.entry.id.clone(),
            node_id: String::new(),
            status: AuthSessionStatus::Authenticated,
            qr_image_base64: None,
            novnc_url: None,
            message: None,
            created_at: now,
            updated_at: now,
        })
    }

    async fn publish(
        &self,
        _task_id: &str,
        _tier: ExecutionTier,
        _request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        Err(CoreError::Unsupported(format!(
            "external MCP plugin '{}' exposes tools via call_custom_tool",
            self.entry.id
        )))
    }

    async fn resume_publish(&self, _task_id: &str) -> CoreResult<ContentPublishResult> {
        Err(CoreError::Unsupported(format!(
            "external MCP plugin '{}' does not support resume_publish",
            self.entry.id
        )))
    }

    async fn cancel_publish(&self, _task_id: &str) -> CoreResult<ContentPublishResult> {
        Err(CoreError::Unsupported(format!(
            "external MCP plugin '{}' does not support cancel_publish",
            self.entry.id
        )))
    }

    async fn call_custom_tool(&self, tool_name: &str, args: Value) -> CoreResult<Value> {
        let remote_name = self
            .tool_map
            .read()
            .ok()
            .and_then(|g| g.get(tool_name).cloned())
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "external plugin '{}' has no tool '{tool_name}'",
                    self.entry.id
                ))
            })?;

        let raw = self.client.call_tool(&remote_name, args).await?;
        Ok(json!({
            "plugin_id": self.entry.id,
            "tool": tool_name,
            "remote_tool": remote_name,
            "result": raw,
        }))
    }
}

/// Manages the lifecycle of all mounted external MCP plugins.
#[derive(Clone, Default)]
pub struct ExternalPluginManager {
    plugins: Arc<RwLock<Vec<Arc<ExternalMcpPlugin>>>>,
}

impl ExternalPluginManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a YAML/JSON config file, mount every enabled external plugin, discover its tools,
    /// and register it into `registry`.
    pub async fn mount_from_file(
        &self,
        path: &Path,
        registry: &PluginRegistry,
    ) -> CoreResult<Vec<String>> {
        let cfg = ExternalPluginsConfig::from_file(path)?;
        self.mount_config(&cfg, registry).await
    }

    pub async fn mount_config(
        &self,
        cfg: &ExternalPluginsConfig,
        registry: &PluginRegistry,
    ) -> CoreResult<Vec<String>> {
        let mut mounted = Vec::new();
        for entry in &cfg.plugins {
            if !entry.is_enabled() {
                continue;
            }
            let id = self.mount_entry(entry.clone(), registry).await?;
            mounted.push(id);
        }
        Ok(mounted)
    }

    pub async fn mount_entry(
        &self,
        entry: ExternalPluginEntry,
        registry: &PluginRegistry,
    ) -> CoreResult<String> {
        let plugin = Arc::new(ExternalMcpPlugin::from_entry(entry.clone())?);
        plugin.refresh_tools().await?;
        registry.register_plugin(Arc::clone(&plugin) as Arc<dyn PlatformPlugin>)?;
        if let Ok(mut guard) = self.plugins.write() {
            guard.push(plugin);
        }
        Ok(entry.id)
    }

    pub async fn shutdown_all(&self) {
        let list = self.plugins.read().map(|g| g.clone()).unwrap_or_default();
        for p in list {
            let _ = p.shutdown().await;
        }
    }
}
