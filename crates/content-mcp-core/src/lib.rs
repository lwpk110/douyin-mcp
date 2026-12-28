//! Core abstractions for the multi-platform Content Platform MCP & Web-to-MCP framework (ADR-0002).

pub mod domain;
pub mod error;
pub mod media;
pub mod plugin;
pub mod protocol;
pub mod security;

pub use domain::{
    AccountRecord, AuthSessionInfo, AuthSessionStatus, ContentKind, ContentPublishRequest,
    ContentPublishResult, ExecutionTier, NodeCapability, NodeInfo, NodeStatus, PlatformDescriptor,
    PluginKind, PublishMode, PublishTaskRecord, PublishTaskStatus, ToolDescriptor,
};
pub use error::{CoreError, CoreResult};
pub use media::{MediaCache, MediaCacheStats, MediaRef, ResolvedMedia};
pub use plugin::{
    DeclarativeEndpoint, DeclarativePackManifest, ExternalMcpManifest, ExternalMcpTransport,
    PlatformPlugin, PluginRegistry, TierExecutionOutcome, TierExecutor,
};
pub use protocol::{
    legacy_tool_aliases, resolve_legacy_tool_alias, resolve_platform_alias, LegacyToolAlias,
    NodeMessage, ServerMessage, NODE_PROTOCOL_VERSION,
};
pub use security::{
    ensure_private_dir, hash_api_key, redact_sensitive, write_private_file, SecretCipher,
    ENV_MASTER_KEY,
};
