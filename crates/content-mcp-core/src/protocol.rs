use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    AuthSessionInfo, ContentPublishRequest, ContentPublishResult, NodeCapability, PublishTaskStatus,
};

/// Wire protocol version exchanged over `/ws/node`.
pub const NODE_PROTOCOL_VERSION: u32 = 1;

/// Messages sent from an execution node to the control plane over reverse WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeMessage {
    Register {
        protocol_version: u32,
        node_id: String,
        capability: NodeCapability,
    },
    Heartbeat {
        node_id: String,
    },
    AuthResult {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<AuthSessionInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    TaskProgress {
        task_id: String,
        status: PublishTaskStatus,
        message: String,
    },
    TaskResult {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ContentPublishResult>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CustomToolResult {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Error {
        message: String,
    },
}

/// Messages sent from the control plane to an execution node over reverse WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Registered {
        protocol_version: u32,
        node_id: String,
    },
    HeartbeatAck,
    AuthStart {
        request_id: String,
        tenant_id: String,
        account_id: String,
        platform: String,
        auth_session_id: String,
    },
    AuthStatusQuery {
        request_id: String,
        platform: String,
        auth_session_id: String,
    },
    TaskDispatch {
        request_id: String,
        task_id: String,
        request: Box<ContentPublishRequest>,
    },
    TaskResume {
        request_id: String,
        platform: String,
        account_id: String,
        task_id: String,
    },
    TaskCancel {
        request_id: String,
        platform: String,
        account_id: String,
        task_id: String,
    },
    CustomToolInvoke {
        request_id: String,
        platform: String,
        tool_name: String,
        args: Value,
    },
    Error {
        message: String,
    },
}

/// Mapping from legacy `douyin_*` MCP tool names to unified Content Platform MCP tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyToolAlias {
    pub legacy_name: &'static str,
    pub target_tool: &'static str,
    pub default_platform: Option<&'static str>,
}

const LEGACY_ALIASES: &[LegacyToolAlias] = &[
    LegacyToolAlias {
        legacy_name: "douyin_publish_video",
        target_tool: "content_publish",
        default_platform: Some("douyin"),
    },
    LegacyToolAlias {
        legacy_name: "douyin_publish_status",
        target_tool: "content_publish_status",
        default_platform: Some("douyin"),
    },
    LegacyToolAlias {
        legacy_name: "douyin_publish_resume",
        target_tool: "content_publish_resume",
        default_platform: Some("douyin"),
    },
    LegacyToolAlias {
        legacy_name: "douyin_publish_cancel",
        target_tool: "content_publish_cancel",
        default_platform: Some("douyin"),
    },
    LegacyToolAlias {
        legacy_name: "douyin_auth_status",
        target_tool: "account_auth_status",
        default_platform: Some("douyin"),
    },
    LegacyToolAlias {
        legacy_name: "douyin_auth_start",
        target_tool: "account_auth_start",
        default_platform: Some("douyin"),
    },
];

pub fn legacy_tool_aliases() -> &'static [LegacyToolAlias] {
    LEGACY_ALIASES
}

pub fn resolve_legacy_tool_alias(name: &str) -> Option<&'static LegacyToolAlias> {
    LEGACY_ALIASES.iter().find(|a| a.legacy_name == name)
}

/// Normalize platform aliases (e.g. `xhs` -> `xiaohongshu`, `bjh` -> `baijiahao`,
/// `mp` -> `wechat_mp`, `channels`/`sph` -> `wechat_channels`, `dy` -> `douyin`).
pub fn resolve_platform_alias(raw: &str) -> &str {
    match raw.trim() {
        "dy" | "douyin" => "douyin",
        "xhs" | "xiaohongshu" => "xiaohongshu",
        "bjh" | "baijiahao" => "baijiahao",
        "mp" | "wechat_mp" => "wechat_mp",
        "channels" | "sph" | "wechat_channels" => "wechat_channels",
        other => other,
    }
}
