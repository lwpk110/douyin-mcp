use std::collections::BTreeMap;

use content_mcp_core::{
    ContentKind, CoreError, CoreResult, ExecutionTier, PlatformDescriptor, PluginKind,
    ToolDescriptor,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Full Phase 2 declarative plugin manifest supporting YAML and JSON formats.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeclarativePluginManifest {
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub base_url: String,
    #[serde(default)]
    pub supported_content_kinds: Vec<ContentKind>,
    #[serde(default)]
    pub supports_draft: bool,
    #[serde(default)]
    pub supports_schedule: bool,
    #[serde(default)]
    pub auth_probe: Option<AuthProbeConfig>,
    #[serde(default)]
    pub session_headers: Vec<SessionHeaderBinding>,
    #[serde(default)]
    pub actions: DeclarativeActions,
    #[serde(default)]
    pub custom_tools: Vec<CustomToolDef>,
}

/// Session header / cookie dependency declaration (never stores raw secret values).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SessionHeaderBinding {
    /// Logical key used inside templates, e.g. `cookie` or `authorization` or `x-csrf-token`.
    pub name: String,
    /// HTTP header name sent on the wire (e.g. `Cookie`, `Authorization`, `X-CSRF-Token`).
    pub header_name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
}

/// Login state probe configuration.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AuthProbeConfig {
    pub url: String,
    #[serde(default = "default_get_method")]
    pub method: String,
    #[serde(default = "default_expected_status")]
    pub expected_status: u16,
    #[serde(default)]
    pub json_assert_pointer: Option<String>,
    #[serde(default)]
    pub json_assert_equals: Option<Value>,
    #[serde(default)]
    pub login_url_patterns: Vec<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn default_get_method() -> String {
    "GET".to_string()
}

fn default_expected_status() -> u16 {
    200
}

/// Standard lifecycle actions defined in a declarative plugin.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeclarativeActions {
    #[serde(default)]
    pub publish: Option<ActionDef>,
    #[serde(default)]
    pub status: Option<ActionDef>,
    #[serde(default)]
    pub auth_check: Option<ActionDef>,
}

/// An executable action with L2 protocol steps and optional L3 DOM fallback steps.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ActionDef {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub steps: Vec<HttpStepDef>,
    #[serde(default)]
    pub dom_fallback: Vec<DomStepDef>,
    /// Optional mapping from output keys (e.g. `remote_item_id`, `remote_url`, `status`)
    /// to template expressions referencing `{{steps.<id>.<field>}}`.
    #[serde(default)]
    pub output_mapping: BTreeMap<String, String>,
}

/// A custom MCP tool exposed directly by this declarative plugin.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CustomToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub steps: Vec<HttpStepDef>,
    #[serde(default)]
    pub dom_fallback: Vec<DomStepDef>,
    #[serde(default)]
    pub output_mapping: BTreeMap<String, String>,
}

/// Body encoding for an L2 HTTP step.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestBodySpec {
    None,
    Json { value: Value },
    Form { fields: BTreeMap<String, String> },
    Multipart { fields: Vec<MultipartFieldSpec> },
    Raw { content_type: String, body: String },
}

/// One part in a multipart/form-data request.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MultipartFieldSpec {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
}

/// Single L2 HTTP/in-page-fetch step inside an action or custom tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HttpStepDef {
    pub id: String,
    #[serde(default = "default_post_method")]
    pub method: String,
    /// Absolute URL or path relative to `base_url`. Supports `{{input.xxx}}` and `{{steps.prev.xxx}}`.
    pub url: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<RequestBodySpec>,
    #[serde(default)]
    pub in_page_fetch: bool,
    /// Expected HTTP status codes (defaults to 2xx if empty).
    #[serde(default)]
    pub expected_statuses: Vec<u16>,
    /// Named extraction rules applied to the JSON response body.
    /// Values may be JSON Pointer (`/data/id`) or simple JSONPath (`$.data.id`, `$.items[0].id`).
    #[serde(default)]
    pub extract: BTreeMap<String, String>,
}

fn default_post_method() -> String {
    "POST".to_string()
}

/// Single L3 CDP DOM fallback step.
///
/// Hard compliance rule: `DetectCaptchaOrRisk` always suspends the task with
/// `CoreError::InterventionRequired` and NEVER attempts to bypass.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DomStepDef {
    Goto {
        url: String,
    },
    WaitSelector {
        selector: String,
        #[serde(default = "default_wait_ms")]
        timeout_ms: u64,
    },
    Fill {
        selector: String,
        value: String,
    },
    Click {
        selector: String,
    },
    UploadFile {
        selector: String,
        file_path: String,
    },
    ExtractText {
        selector: String,
        save_as: String,
    },
    DetectCaptchaOrRisk {
        #[serde(default)]
        selectors: Vec<String>,
        #[serde(default)]
        keywords: Vec<String>,
    },
}

fn default_wait_ms() -> u64 {
    10_000
}

impl DeclarativePluginManifest {
    pub fn from_yaml(yaml: &str) -> CoreResult<Self> {
        let manifest: Self = serde_yaml::from_str(yaml).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid declarative plugin YAML: {e}"))
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn from_json(json: &str) -> CoreResult<Self> {
        let manifest: Self = serde_json::from_str(json).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid declarative plugin JSON: {e}"))
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn from_str_auto(raw: &str, hint_ext: Option<&str>) -> CoreResult<Self> {
        match hint_ext.map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("json") => Self::from_json(raw),
            Some("yaml" | "yml") => Self::from_yaml(raw),
            _ => {
                let trimmed = raw.trim_start();
                if trimmed.starts_with('{') {
                    Self::from_json(raw)
                } else {
                    Self::from_yaml(raw)
                }
            }
        }
    }

    pub fn to_yaml(&self) -> CoreResult<String> {
        serde_yaml::to_string(self).map_err(|e| {
            CoreError::Internal(format!("failed to serialize declarative plugin YAML: {e}"))
        })
    }

    pub fn to_json_pretty(&self) -> CoreResult<String> {
        serde_json::to_string_pretty(self).map_err(|e| {
            CoreError::Internal(format!("failed to serialize declarative plugin JSON: {e}"))
        })
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.id.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative plugin requires non-empty id".into(),
            ));
        }
        if self.display_name.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative plugin requires non-empty display_name".into(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative plugin requires non-empty version".into(),
            ));
        }
        if self.base_url.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "declarative plugin requires non-empty base_url".into(),
            ));
        }
        for tool in &self.custom_tools {
            if tool.name.trim().is_empty() {
                return Err(CoreError::InvalidArgument(
                    "custom_tool requires non-empty name".into(),
                ));
            }
            if !tool.input_schema.is_object() {
                return Err(CoreError::InvalidArgument(format!(
                    "custom_tool '{}' input_schema must be a JSON object",
                    tool.name
                )));
            }
        }
        Ok(())
    }

    pub fn to_descriptor(&self) -> PlatformDescriptor {
        let mut supported_tiers = Vec::new();
        let has_l2 = self
            .actions
            .publish
            .as_ref()
            .is_some_and(|a| !a.steps.is_empty())
            || self.custom_tools.iter().any(|t| !t.steps.is_empty())
            || self.auth_probe.is_some();
        let has_l3 = self
            .actions
            .publish
            .as_ref()
            .is_some_and(|a| !a.dom_fallback.is_empty())
            || self.custom_tools.iter().any(|t| !t.dom_fallback.is_empty());

        if has_l2 || !has_l3 {
            supported_tiers.push(ExecutionTier::L2NetworkProtocol);
        }
        if has_l3 {
            supported_tiers.push(ExecutionTier::L3BrowserDom);
        }

        let tools = self
            .custom_tools
            .iter()
            .map(|t| ToolDescriptor {
                name: t.name.clone(),
                platform: self.id.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
                read_only: t.read_only,
                min_tier: if !t.steps.is_empty() {
                    ExecutionTier::L2NetworkProtocol
                } else {
                    ExecutionTier::L3BrowserDom
                },
            })
            .collect();

        PlatformDescriptor {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            kind: PluginKind::DeclarativePack,
            supported_kinds: if self.supported_content_kinds.is_empty() {
                vec![ContentKind::Article]
            } else {
                self.supported_content_kinds.clone()
            },
            supported_tiers,
            supports_draft: self.supports_draft,
            supports_schedule: self.supports_schedule,
            tools,
        }
    }
}
