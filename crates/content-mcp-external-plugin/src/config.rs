use std::collections::BTreeMap;
use std::path::Path;

use content_mcp_core::{ContentKind, CoreError, CoreResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Top-level YAML/JSON configuration mounting external cross-language MCP plugins.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPluginsConfig {
    #[serde(default)]
    pub plugins: Vec<ExternalPluginEntry>,
}

/// One external MCP plugin mount definition.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExternalPluginEntry {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub tool_prefix: Option<String>,
    #[serde(default)]
    pub supported_content_kinds: Vec<ContentKind>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_auto_restart")]
    pub auto_restart: bool,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(flatten)]
    pub transport: ExternalTransportConfig,
}

fn default_timeout_secs() -> u64 {
    30
}

fn default_auto_restart() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum ExternalTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl ExternalPluginEntry {
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Namespace prefix applied to discovered tools: `<tool_prefix>__<tool>` or `<id>__<tool>`.
    pub fn effective_prefix(&self) -> String {
        self.tool_prefix
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.id)
            .to_string()
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.id.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "external plugin requires non-empty id".into(),
            ));
        }
        if self.display_name.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "external plugin requires non-empty display_name".into(),
            ));
        }
        match &self.transport {
            ExternalTransportConfig::Stdio { command, .. } if command.trim().is_empty() => {
                return Err(CoreError::InvalidArgument(format!(
                    "external stdio plugin '{}' requires non-empty command",
                    self.id
                )));
            }
            ExternalTransportConfig::StreamableHttp { url, .. } if url.trim().is_empty() => {
                return Err(CoreError::InvalidArgument(format!(
                    "external HTTP plugin '{}' requires non-empty url",
                    self.id
                )));
            }
            _ => {}
        }
        Ok(())
    }
}

impl ExternalPluginsConfig {
    pub fn from_file(path: &Path) -> CoreResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            CoreError::InvalidArgument(format!(
                "failed to read external plugins config '{}': {e}",
                path.display()
            ))
        })?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());
        let cfg: Self = match ext.as_deref() {
            Some("json") => serde_json::from_str(&raw).map_err(|e| {
                CoreError::InvalidArgument(format!("invalid external plugins JSON config: {e}"))
            })?,
            _ => serde_yaml::from_str(&raw).map_err(|e| {
                CoreError::InvalidArgument(format!("invalid external plugins YAML config: {e}"))
            })?,
        };
        for entry in &cfg.plugins {
            entry.validate()?;
        }
        Ok(cfg)
    }
}
