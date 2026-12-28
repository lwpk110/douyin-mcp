//! Declarative YAML/JSON plugin engine with L2 HTTP protocol replay,
//! L3 CDP DOM fallback, and directory hot-reload (ADR-0002 Phase 2).

pub mod l2;
pub mod l3;
pub mod loader;
pub mod manifest;
pub mod plugin;
pub mod template;

pub use l2::{render_http_step, InPageFetchBridge, L2ProtocolRunner, RenderedHttpRequest};
pub use l3::{DomDriver, L3DomRunner};
pub use loader::{DeclarativePluginLoader, PluginHotReloader, ReloadReport};
pub use manifest::{
    ActionDef, AuthProbeConfig, CustomToolDef, DeclarativeActions, DeclarativePluginManifest,
    DomStepDef, HttpStepDef, MultipartFieldSpec, RequestBodySpec, SessionHeaderBinding,
};
pub use plugin::DeclarativePlugin;
pub use template::{extract_json_value, extract_template_vars, TemplateContext};
