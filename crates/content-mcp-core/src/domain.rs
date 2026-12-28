use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::media::MediaRef;

/// Unified content types supported across platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Video,
    ImageText,
    Article,
}

impl ContentKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::ImageText => "image_text",
            Self::Article => "article",
        }
    }
}

/// Publish delivery mode.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PublishMode {
    #[default]
    PublishNow,
    Draft,
    Scheduled {
        publish_at: DateTime<Utc>,
    },
}

/// Three-tier unified execution engine ordered from highest efficiency to fallback.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTier {
    /// L1: Official API / Official MCP.
    L1Official,
    /// L2: Network protocol layer (Web-to-MCP core: in-page fetch / session HTTP replay).
    L2NetworkProtocol,
    /// L3: Headed native CDP browser DOM fallback with human-like pacing.
    L3BrowserDom,
}

impl ExecutionTier {
    pub const ALL: [Self; 3] = [
        Self::L1Official,
        Self::L2NetworkProtocol,
        Self::L3BrowserDom,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::L1Official => "l1_official",
            Self::L2NetworkProtocol => "l2_network_protocol",
            Self::L3BrowserDom => "l3_browser_dom",
        }
    }
}

/// Dual-mode extensible plugin classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// Compiled Rust crate implementing `PlatformPlugin`.
    BuiltinRust,
    /// Hot-reloadable YAML/JSON declarative pack (Phase 1 schema, Phase 2 runtime).
    DeclarativePack,
    /// Out-of-process cross-language MCP plugin (Phase 1 interface, Phase 2 runtime).
    ExternalMcp,
}

/// Dynamic tool metadata exposed by a platform or site plugin.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ToolDescriptor {
    pub name: String,
    pub platform: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
    pub min_tier: ExecutionTier,
}

/// Static + capability descriptor registered by a plugin.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PlatformDescriptor {
    pub id: String,
    pub display_name: String,
    pub kind: PluginKind,
    pub supported_kinds: Vec<ContentKind>,
    pub supported_tiers: Vec<ExecutionTier>,
    #[serde(default)]
    pub supports_draft: bool,
    #[serde(default)]
    pub supports_schedule: bool,
    #[serde(default)]
    pub tools: Vec<ToolDescriptor>,
}

/// Node connection status persisted in control plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Online,
    Offline,
}

/// Capabilities advertised by an execution node on connect/register.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct NodeCapability {
    pub platforms: Vec<String>,
    pub supported_tiers: Vec<ExecutionTier>,
    #[serde(default)]
    pub supports_headed_browser: bool,
    #[serde(default)]
    pub bound_accounts: Vec<String>,
    #[serde(default)]
    pub custom_tools: Vec<ToolDescriptor>,
}

/// Control-plane view of an execution node.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NodeInfo {
    pub node_id: String,
    pub status: NodeStatus,
    pub capability: NodeCapability,
    pub last_heartbeat_at: DateTime<Utc>,
    pub connected_at: DateTime<Utc>,
}

/// Account record bound to a single execution node (Account-to-Node Affinity).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AccountRecord {
    pub tenant_id: String,
    pub account_id: String,
    pub platform: String,
    pub node_id: String,
    pub auth_status: AuthSessionStatus,
    pub last_auth_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Async authentication session lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthSessionStatus {
    Pending,
    AwaitingUserAction,
    Authenticated,
    Failed,
    Expired,
}

/// Unified async authentication session with reserved remote QR / noVNC handoff fields.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AuthSessionInfo {
    pub auth_session_id: String,
    pub tenant_id: String,
    pub account_id: String,
    pub platform: String,
    pub node_id: String,
    pub status: AuthSessionStatus,
    /// Optional base64-encoded QR screenshot for remote takeover (reserved in Phase 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_image_base64: Option<String>,
    /// Optional noVNC browser takeover URL for remote environments (reserved in Phase 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub novnc_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Control-plane task lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublishTaskStatus {
    Pending,
    Queued,
    AwaitingAuth,
    Running,
    NeedsIntervention,
    Succeeded,
    Failed,
    Cancelled,
}

impl PublishTaskStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Pending => matches!(
                next,
                Self::Queued | Self::AwaitingAuth | Self::Running | Self::Failed | Self::Cancelled
            ),
            Self::Queued => matches!(
                next,
                Self::AwaitingAuth
                    | Self::Running
                    | Self::NeedsIntervention
                    | Self::Failed
                    | Self::Cancelled
            ),
            Self::AwaitingAuth => matches!(
                next,
                Self::Running | Self::NeedsIntervention | Self::Failed | Self::Cancelled
            ),
            Self::Running => matches!(
                next,
                Self::AwaitingAuth
                    | Self::NeedsIntervention
                    | Self::Succeeded
                    | Self::Failed
                    | Self::Cancelled
            ),
            Self::NeedsIntervention => matches!(
                next,
                Self::Running | Self::Succeeded | Self::Failed | Self::Cancelled
            ),
            Self::Succeeded | Self::Failed | Self::Cancelled => false,
        }
    }
}

/// Unified publish request accepted by control plane and dispatched to plugins.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContentPublishRequest {
    pub tenant_id: String,
    pub account_id: String,
    pub platform: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_horizontal: Option<MediaRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_vertical: Option<MediaRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_tier: Option<ExecutionTier>,
    #[serde(default)]
    pub extra: Value,
}

/// Result returned by a platform plugin execution.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContentPublishResult {
    pub task_id: String,
    pub status: PublishTaskStatus,
    pub execution_tier: Option<ExecutionTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

/// Persisted publish task record stored in `content-mcp-storage`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PublishTaskRecord {
    pub task_id: String,
    pub tenant_id: String,
    pub account_id: String,
    pub platform: String,
    pub node_id: Option<String>,
    pub idempotency_key: String,
    pub kind: ContentKind,
    pub status: PublishTaskStatus,
    pub execution_tier: Option<ExecutionTier>,
    pub request_json: Value,
    pub result_json: Option<Value>,
    pub message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
