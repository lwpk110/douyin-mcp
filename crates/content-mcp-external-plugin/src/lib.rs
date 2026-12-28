//! External cross-language MCP plugin runtime (stdio subprocess + Streamable HTTP)
//! for Content Platform MCP (ADR-0002 Phase 2).

pub mod client;
pub mod config;
pub mod plugin;

pub use client::{DiscoveredTool, ExternalMcpClient, HttpMcpClient, StdioMcpClient};
pub use config::{ExternalPluginEntry, ExternalPluginsConfig, ExternalTransportConfig};
pub use plugin::{ExternalMcpPlugin, ExternalPluginManager};
