use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    AuthSessionInfo, ContentKind, ContentPublishRequest, ContentPublishResult, ExecutionTier,
    PlatformDescriptor, PluginKind, ToolDescriptor,
};
use crate::error::{CoreError, CoreResult};

/// Unified platform plugin trait implemented by built-in Rust plugins (and future L2/external adapters).
#[async_trait]
pub trait PlatformPlugin: Send + Sync {
    /// Static metadata & capability declaration for this platform plugin.
    fn descriptor(&self) -> PlatformDescriptor;

    /// Ordered execution tiers currently available in this runtime environment.
    fn available_tiers(&self) -> Vec<ExecutionTier> {
        self.descriptor().supported_tiers
    }

    /// Initiate an async authentication session for an account on this platform.
    async fn start_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        node_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo>;

    /// Poll/query an active authentication session.
    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo>;

    /// Execute a publish/draft/schedule request under the given task_id and resolved tier.
    async fn publish(
        &self,
        task_id: &str,
        tier: ExecutionTier,
        request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult>;

    /// Resume a task that paused in `NeedsIntervention` after human verification.
    async fn resume_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult>;

    /// Cancel a task before irreversible submission.
    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult>;

    /// Invoke a dynamic platform-specific extension tool registered by this plugin.
    async fn call_custom_tool(&self, tool_name: &str, args: Value) -> CoreResult<Value> {
        Err(CoreError::NotFound(format!(
            "plugin '{}' does not implement custom tool '{tool_name}' (args={})",
            self.descriptor().id,
            args.is_object()
        )))
    }
}

/// Declarative YAML/JSON site pack schema (Phase 1 contract; Phase 2 hot-reload executor).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeclarativePackManifest {
    pub pack_id: String,
    pub version: String,
    pub platform: String,
    pub display_name: String,
    pub base_url: String,
    #[serde(default)]
    pub supported_kinds: Vec<ContentKind>,
    #[serde(default)]
    pub endpoints: Vec<DeclarativeEndpoint>,
    #[serde(default)]
    pub tools: Vec<ToolDescriptor>,
}

/// Declarative HTTP/in-page fetch endpoint mapped to an MCP tool or action.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeclarativeEndpoint {
    pub name: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub in_page_fetch: bool,
    #[serde(default)]
    pub description: String,
}

impl DeclarativePackManifest {
    pub fn from_yaml(yaml: &str) -> CoreResult<Self> {
        let manifest: Self = serde_yaml::from_str(yaml)
            .map_err(|e| CoreError::InvalidArgument(format!("invalid declarative YAML: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn from_json(json: &str) -> CoreResult<Self> {
        let manifest: Self = serde_json::from_str(json)
            .map_err(|e| CoreError::InvalidArgument(format!("invalid declarative JSON: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.pack_id.trim().is_empty() || self.platform.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative pack requires non-empty pack_id and platform".to_string(),
            ));
        }
        if self.base_url.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative pack requires non-empty base_url".to_string(),
            ));
        }
        Ok(())
    }

    pub fn to_descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: self.platform.clone(),
            display_name: self.display_name.clone(),
            kind: PluginKind::DeclarativePack,
            supported_kinds: self.supported_kinds.clone(),
            supported_tiers: vec![
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: false,
            supports_schedule: false,
            tools: self.tools.clone(),
        }
    }
}

/// Transport configuration for an out-of-process external MCP plugin (Phase 2 runtime).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum ExternalMcpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env_keys: Vec<String>,
    },
    StreamableHttp {
        url: String,
    },
}

/// External cross-language MCP plugin manifest (Phase 1 contract; Phase 2 runtime mount).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExternalMcpManifest {
    pub plugin_id: String,
    pub platform: String,
    pub display_name: String,
    #[serde(flatten)]
    pub transport: ExternalMcpTransport,
    #[serde(default)]
    pub tool_prefix: Option<String>,
    #[serde(default)]
    pub supported_kinds: Vec<ContentKind>,
    #[serde(default)]
    pub tools: Vec<ToolDescriptor>,
}

impl ExternalMcpManifest {
    pub fn validate(&self) -> CoreResult<()> {
        if self.plugin_id.trim().is_empty() || self.platform.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "external MCP manifest requires non-empty plugin_id and platform".to_string(),
            ));
        }
        Ok(())
    }

    pub fn to_descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: self.platform.clone(),
            display_name: self.display_name.clone(),
            kind: PluginKind::ExternalMcp,
            supported_kinds: self.supported_kinds.clone(),
            supported_tiers: vec![ExecutionTier::L1Official, ExecutionTier::L2NetworkProtocol],
            supports_draft: false,
            supports_schedule: false,
            tools: self.tools.clone(),
        }
    }
}

/// Result of running a tiered execution with automatic fallback.
#[derive(Debug, Clone)]
pub struct TierExecutionOutcome {
    pub tier_used: ExecutionTier,
    pub result: ContentPublishResult,
    pub attempted_tiers: Vec<ExecutionTier>,
}

/// Three-tier automatic degradation runner (L1 -> L2 -> L3).
pub struct TierExecutor;

impl TierExecutor {
    /// Execute a publish request across ordered available tiers, falling back only
    /// on recoverable tier-unavailable/unsupported/timeout errors.
    ///
    /// Never falls back or retries on [`CoreError::InterventionRequired`].
    pub async fn execute_publish(
        plugin: &dyn PlatformPlugin,
        task_id: &str,
        request: &ContentPublishRequest,
    ) -> CoreResult<TierExecutionOutcome> {
        let mut tiers = plugin.available_tiers();
        tiers.sort();
        tiers.dedup();
        if tiers.is_empty() {
            return Err(CoreError::Unsupported(format!(
                "plugin '{}' exposes no available execution tiers",
                plugin.descriptor().id
            )));
        }

        if let Some(preferred) = request.preferred_tier {
            if let Some(pos) = tiers.iter().position(|t| *t == preferred) {
                tiers.remove(pos);
                tiers.insert(0, preferred);
            }
        }

        let mut attempted = Vec::new();
        let mut last_err = None;
        for tier in tiers {
            attempted.push(tier);
            match plugin.publish(task_id, tier, request).await {
                Ok(result) => {
                    return Ok(TierExecutionOutcome {
                        tier_used: tier,
                        result,
                        attempted_tiers: attempted,
                    });
                }
                Err(err) if err.allows_tier_fallback() => {
                    tracing::warn!(
                        plugin = %plugin.descriptor().id,
                        tier = tier.as_str(),
                        error = %err,
                        "execution tier unavailable; falling back to next tier"
                    );
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::TierUnavailable("all execution tiers failed".to_string())
        }))
    }
}

/// Thread-safe registry holding built-in Rust plugins, declarative pack manifests,
/// and external MCP plugin manifests.
#[derive(Clone, Default)]
pub struct PluginRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

#[derive(Default)]
struct RegistryInner {
    builtin: BTreeMap<String, Arc<dyn PlatformPlugin>>,
    declarative: BTreeMap<String, DeclarativePackManifest>,
    external: BTreeMap<String, ExternalMcpManifest>,
    tool_routes: BTreeMap<String, String>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_plugin(&self, plugin: Arc<dyn PlatformPlugin>) -> CoreResult<()> {
        let desc = plugin.descriptor();
        let id = desc.id.trim().to_string();
        if id.is_empty() {
            return Err(CoreError::InvalidArgument(
                "plugin descriptor id cannot be empty".to_string(),
            ));
        }
        let mut inner = self
            .inner
            .write()
            .map_err(|_| CoreError::Internal("plugin registry poisoned".to_string()))?;
        // Remove stale tool routes owned by this platform before registering updated routes.
        inner.tool_routes.retain(|_, owner| owner != &id);
        for tool in &desc.tools {
            inner.tool_routes.insert(tool.name.clone(), id.clone());
        }
        inner.builtin.insert(id, plugin);
        Ok(())
    }

    pub fn unregister_plugin(&self, platform: &str) -> CoreResult<bool> {
        let mut inner = self
            .inner
            .write()
            .map_err(|_| CoreError::Internal("plugin registry poisoned".to_string()))?;
        let removed = inner.builtin.remove(platform).is_some();
        if removed {
            inner.tool_routes.retain(|_, owner| owner != platform);
        }
        Ok(removed)
    }

    pub fn register_declarative_pack(&self, manifest: DeclarativePackManifest) -> CoreResult<()> {
        manifest.validate()?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| CoreError::Internal("plugin registry poisoned".to_string()))?;
        for tool in &manifest.tools {
            inner
                .tool_routes
                .insert(tool.name.clone(), manifest.platform.clone());
        }
        inner
            .declarative
            .insert(manifest.platform.clone(), manifest);
        Ok(())
    }

    pub fn register_external_mcp(&self, manifest: ExternalMcpManifest) -> CoreResult<()> {
        manifest.validate()?;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| CoreError::Internal("plugin registry poisoned".to_string()))?;
        for tool in &manifest.tools {
            inner
                .tool_routes
                .insert(tool.name.clone(), manifest.platform.clone());
        }
        inner.external.insert(manifest.platform.clone(), manifest);
        Ok(())
    }

    pub fn get_plugin(&self, platform: &str) -> Option<Arc<dyn PlatformPlugin>> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.builtin.get(platform).cloned())
    }

    pub fn list_plugin_ids(&self) -> Vec<String> {
        self.inner
            .read()
            .ok()
            .map(|g| g.builtin.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn list_descriptors(&self) -> Vec<PlatformDescriptor> {
        let Ok(inner) = self.inner.read() else {
            return Vec::new();
        };
        let mut out: Vec<PlatformDescriptor> =
            inner.builtin.values().map(|p| p.descriptor()).collect();
        for manifest in inner.declarative.values() {
            if !inner.builtin.contains_key(&manifest.platform) {
                out.push(manifest.to_descriptor());
            }
        }
        for manifest in inner.external.values() {
            if !inner.builtin.contains_key(&manifest.platform)
                && !inner.declarative.contains_key(&manifest.platform)
            {
                out.push(manifest.to_descriptor());
            }
        }
        out
    }

    pub fn list_all_tools(&self) -> Vec<ToolDescriptor> {
        self.list_descriptors()
            .into_iter()
            .flat_map(|d| d.tools)
            .collect()
    }

    pub fn find_platform_for_tool(&self, tool_name: &str) -> Option<String> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.tool_routes.get(tool_name).cloned())
    }
}
