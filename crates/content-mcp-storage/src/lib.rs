//! Persistent storage abstraction (`Storage` trait) and built-in SQLite backend (ADR-0002).

pub mod sqlite;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use content_mcp_core::{
    AccountRecord, AuthSessionInfo, AuthSessionStatus, CoreResult, NodeCapability, NodeInfo,
    NodeStatus, PublishTaskRecord, PublishTaskStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use sqlite::SqliteStorage;

/// Authenticated tenant context resolved from an API key hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantRecord {
    pub tenant_id: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
}

/// Abstract persistence backend for `content-mcp-server`.
///
/// Phase 1 ships [`SqliteStorage`]. Phase 3 may implement this trait for PostgreSQL.
#[async_trait]
pub trait Storage: Send + Sync {
    async fn upsert_tenant(&self, tenant_id: &str, display_name: &str) -> CoreResult<TenantRecord>;

    async fn create_api_key(&self, tenant_id: &str, raw_key: &str, label: &str) -> CoreResult<()>;

    async fn verify_api_key(&self, raw_key: &str) -> CoreResult<Option<TenantRecord>>;

    async fn upsert_node(&self, node_id: &str, capability: &NodeCapability)
        -> CoreResult<NodeInfo>;

    async fn touch_node_heartbeat(&self, node_id: &str) -> CoreResult<()>;

    async fn set_node_status(&self, node_id: &str, status: NodeStatus) -> CoreResult<()>;

    async fn get_node(&self, node_id: &str) -> CoreResult<Option<NodeInfo>>;

    async fn list_nodes(&self) -> CoreResult<Vec<NodeInfo>>;

    async fn bind_account(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
        node_id: &str,
    ) -> CoreResult<AccountRecord>;

    async fn get_account(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
    ) -> CoreResult<Option<AccountRecord>>;

    async fn list_accounts(&self, tenant_id: &str) -> CoreResult<Vec<AccountRecord>>;

    async fn update_account_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
        status: AuthSessionStatus,
    ) -> CoreResult<()>;

    async fn upsert_auth_session(&self, session: &AuthSessionInfo) -> CoreResult<()>;

    async fn get_auth_session(
        &self,
        tenant_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<Option<AuthSessionInfo>>;

    async fn create_task(&self, task: &PublishTaskRecord) -> CoreResult<()>;

    async fn find_task_by_idempotency(
        &self,
        tenant_id: &str,
        idempotency_key: &str,
    ) -> CoreResult<Option<PublishTaskRecord>>;

    async fn get_task(
        &self,
        tenant_id: &str,
        task_id: &str,
    ) -> CoreResult<Option<PublishTaskRecord>>;

    async fn update_task_state(
        &self,
        task_id: &str,
        status: PublishTaskStatus,
        result_json: Option<&Value>,
        message: Option<&str>,
    ) -> CoreResult<()>;

    async fn list_tasks(&self, tenant_id: &str, limit: usize)
        -> CoreResult<Vec<PublishTaskRecord>>;
}
