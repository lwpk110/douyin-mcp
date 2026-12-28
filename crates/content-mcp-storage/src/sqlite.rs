use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use content_mcp_core::{
    hash_api_key, AccountRecord, AuthSessionInfo, AuthSessionStatus, ContentKind, CoreError,
    CoreResult, ExecutionTier, NodeCapability, NodeInfo, NodeStatus, PublishTaskRecord,
    PublishTaskStatus,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::{Storage, TenantRecord};

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tenants (
    tenant_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS api_keys (
    key_hash TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    label TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY(tenant_id) REFERENCES tenants(tenant_id)
);

CREATE TABLE IF NOT EXISTS nodes (
    node_id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    capability_json TEXT NOT NULL,
    last_heartbeat_at TEXT NOT NULL,
    connected_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS accounts (
    tenant_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    node_id TEXT NOT NULL,
    auth_status TEXT NOT NULL,
    last_auth_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (tenant_id, account_id, platform)
);

CREATE TABLE IF NOT EXISTS auth_sessions (
    auth_session_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    node_id TEXT NOT NULL,
    status TEXT NOT NULL,
    qr_image_base64 TEXT,
    novnc_url TEXT,
    message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS publish_tasks (
    task_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    node_id TEXT,
    idempotency_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    execution_tier TEXT,
    request_json TEXT NOT NULL,
    result_json TEXT,
    message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(tenant_id, idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_publish_tasks_tenant_created
    ON publish_tasks (tenant_id, created_at DESC);
"#;

/// Built-in SQLite storage implementation with automatic schema migrations.
#[derive(Clone)]
pub struct SqliteStorage {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStorage {
    /// Open (or create) a SQLite database at `path` and run idempotent migrations.
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let p = path.as_ref();
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CoreError::Storage(format!(
                        "failed to create sqlite dir '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        let conn = Connection::open(p)
            .map_err(|e| CoreError::Storage(format!("failed to open sqlite db: {e}")))?;
        Self::init_conn(conn)
    }

    /// Open an in-memory SQLite database (useful for tests).
    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| CoreError::Storage(format!("failed to open in-memory sqlite db: {e}")))?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> CoreResult<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| CoreError::Storage(format!("failed to enable WAL: {e}")))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| CoreError::Storage(format!("failed to enable foreign_keys: {e}")))?;
        conn.execute_batch(MIGRATION_V1)
            .map_err(|e| CoreError::Storage(format!("sqlite migration v1 failed: {e}")))?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
            params![now],
        )
        .map_err(|e| CoreError::Storage(format!("failed to record migration version: {e}")))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

fn db_err(err: rusqlite::Error) -> CoreError {
    CoreError::Storage(err.to_string())
}

fn parse_dt(raw: String) -> CoreResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| CoreError::Storage(format!("invalid stored timestamp '{raw}': {e}")))
}

fn parse_json_enum<T: serde::de::DeserializeOwned>(raw: &str) -> CoreResult<T> {
    serde_json::from_value(Value::String(raw.to_string()))
        .map_err(|e| CoreError::Storage(format!("invalid enum value '{raw}': {e}")))
}

fn enum_to_str<T: serde::Serialize>(val: &T) -> CoreResult<String> {
    match serde_json::to_value(val)
        .map_err(|e| CoreError::Storage(format!("failed to serialize enum: {e}")))?
    {
        Value::String(s) => Ok(s),
        other => Err(CoreError::Storage(format!(
            "expected string enum, got {other}"
        ))),
    }
}

#[async_trait]
impl Storage for SqliteStorage {
    async fn upsert_tenant(&self, tenant_id: &str, display_name: &str) -> CoreResult<TenantRecord> {
        let now = Utc::now();
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO tenants (tenant_id, display_name, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(tenant_id) DO UPDATE SET display_name = excluded.display_name",
            params![tenant_id, display_name, now.to_rfc3339()],
        )
        .map_err(db_err)?;
        let created_str: String = conn
            .query_row(
                "SELECT created_at FROM tenants WHERE tenant_id = ?1",
                params![tenant_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(TenantRecord {
            tenant_id: tenant_id.to_string(),
            display_name: display_name.to_string(),
            created_at: parse_dt(created_str)?,
        })
    }

    async fn create_api_key(&self, tenant_id: &str, raw_key: &str, label: &str) -> CoreResult<()> {
        let key_hash = hash_api_key(raw_key);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT OR REPLACE INTO api_keys (key_hash, tenant_id, label, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key_hash, tenant_id, label, now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn verify_api_key(&self, raw_key: &str) -> CoreResult<Option<TenantRecord>> {
        let key_hash = hash_api_key(raw_key);
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT t.tenant_id, t.display_name, t.created_at
                 FROM api_keys k
                 JOIN tenants t ON t.tenant_id = k.tenant_id
                 WHERE k.key_hash = ?1",
                params![key_hash],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((tenant_id, display_name, created_at)) => Ok(Some(TenantRecord {
                tenant_id,
                display_name,
                created_at: parse_dt(created_at)?,
            })),
            None => Ok(None),
        }
    }

    async fn upsert_node(
        &self,
        node_id: &str,
        capability: &NodeCapability,
    ) -> CoreResult<NodeInfo> {
        let now = Utc::now();
        let cap_json = serde_json::to_string(capability)
            .map_err(|e| CoreError::Storage(format!("serialize capability: {e}")))?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO nodes (node_id, status, capability_json, last_heartbeat_at, connected_at)
             VALUES (?1, 'online', ?2, ?3, ?3)
             ON CONFLICT(node_id) DO UPDATE SET
               status = 'online',
               capability_json = excluded.capability_json,
               last_heartbeat_at = excluded.last_heartbeat_at",
            params![node_id, cap_json, now.to_rfc3339()],
        )
        .map_err(db_err)?;
        Ok(NodeInfo {
            node_id: node_id.to_string(),
            status: NodeStatus::Online,
            capability: capability.clone(),
            last_heartbeat_at: now,
            connected_at: now,
        })
    }

    async fn touch_node_heartbeat(&self, node_id: &str) -> CoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE nodes SET status = 'online', last_heartbeat_at = ?2 WHERE node_id = ?1",
            params![node_id, now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn set_node_status(&self, node_id: &str, status: NodeStatus) -> CoreResult<()> {
        let status_str = enum_to_str(&status)?;
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE nodes SET status = ?2 WHERE node_id = ?1",
            params![node_id, status_str],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn get_node(&self, node_id: &str) -> CoreResult<Option<NodeInfo>> {
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT node_id, status, capability_json, last_heartbeat_at, connected_at
                 FROM nodes WHERE node_id = ?1",
                params![node_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((id, st, cap, hb, conn_at)) => Ok(Some(NodeInfo {
                node_id: id,
                status: parse_json_enum(&st)?,
                capability: serde_json::from_str(&cap)
                    .map_err(|e| CoreError::Storage(format!("bad capability_json: {e}")))?,
                last_heartbeat_at: parse_dt(hb)?,
                connected_at: parse_dt(conn_at)?,
            })),
            None => Ok(None),
        }
    }

    async fn list_nodes(&self) -> CoreResult<Vec<NodeInfo>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT node_id, status, capability_json, last_heartbeat_at, connected_at
                 FROM nodes ORDER BY node_id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, st, cap, hb, conn_at) = row.map_err(db_err)?;
            out.push(NodeInfo {
                node_id: id,
                status: parse_json_enum(&st)?,
                capability: serde_json::from_str(&cap)
                    .map_err(|e| CoreError::Storage(format!("bad capability_json: {e}")))?,
                last_heartbeat_at: parse_dt(hb)?,
                connected_at: parse_dt(conn_at)?,
            });
        }
        Ok(out)
    }

    async fn bind_account(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
        node_id: &str,
    ) -> CoreResult<AccountRecord> {
        let now = Utc::now();
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO accounts
             (tenant_id, account_id, platform, node_id, auth_status, last_auth_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', NULL, ?5, ?5)
             ON CONFLICT(tenant_id, account_id, platform) DO UPDATE SET
               node_id = excluded.node_id,
               updated_at = excluded.updated_at",
            params![tenant_id, account_id, platform, node_id, now.to_rfc3339()],
        )
        .map_err(db_err)?;
        Ok(AccountRecord {
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: platform.to_string(),
            node_id: node_id.to_string(),
            auth_status: AuthSessionStatus::Pending,
            last_auth_at: None,
            created_at: now,
            updated_at: now,
        })
    }

    async fn get_account(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
    ) -> CoreResult<Option<AccountRecord>> {
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT tenant_id, account_id, platform, node_id, auth_status, last_auth_at, created_at, updated_at
                 FROM accounts WHERE tenant_id = ?1 AND account_id = ?2 AND platform = ?3",
                params![tenant_id, account_id, platform],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((t, a, p, n, st, la, ca, ua)) => Ok(Some(AccountRecord {
                tenant_id: t,
                account_id: a,
                platform: p,
                node_id: n,
                auth_status: parse_json_enum(&st)?,
                last_auth_at: la.map(parse_dt).transpose()?,
                created_at: parse_dt(ca)?,
                updated_at: parse_dt(ua)?,
            })),
            None => Ok(None),
        }
    }

    async fn list_accounts(&self, tenant_id: &str) -> CoreResult<Vec<AccountRecord>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT tenant_id, account_id, platform, node_id, auth_status, last_auth_at, created_at, updated_at
                 FROM accounts WHERE tenant_id = ?1 ORDER BY updated_at DESC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![tenant_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (t, a, p, n, st, la, ca, ua) = row.map_err(db_err)?;
            out.push(AccountRecord {
                tenant_id: t,
                account_id: a,
                platform: p,
                node_id: n,
                auth_status: parse_json_enum(&st)?,
                last_auth_at: la.map(parse_dt).transpose()?,
                created_at: parse_dt(ca)?,
                updated_at: parse_dt(ua)?,
            });
        }
        Ok(out)
    }

    async fn update_account_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
        status: AuthSessionStatus,
    ) -> CoreResult<()> {
        let now = Utc::now().to_rfc3339();
        let st = enum_to_str(&status)?;
        let last_auth = if status == AuthSessionStatus::Authenticated {
            Some(now.clone())
        } else {
            None
        };
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE accounts
             SET auth_status = ?4, last_auth_at = COALESCE(?5, last_auth_at), updated_at = ?6
             WHERE tenant_id = ?1 AND account_id = ?2 AND platform = ?3",
            params![tenant_id, account_id, platform, st, last_auth, now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn upsert_auth_session(&self, session: &AuthSessionInfo) -> CoreResult<()> {
        let st = enum_to_str(&session.status)?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO auth_sessions
             (auth_session_id, tenant_id, account_id, platform, node_id, status, qr_image_base64, novnc_url, message, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(auth_session_id) DO UPDATE SET
               status = excluded.status,
               qr_image_base64 = excluded.qr_image_base64,
               novnc_url = excluded.novnc_url,
               message = excluded.message,
               updated_at = excluded.updated_at",
            params![
                session.auth_session_id,
                session.tenant_id,
                session.account_id,
                session.platform,
                session.node_id,
                st,
                session.qr_image_base64,
                session.novnc_url,
                session.message,
                session.created_at.to_rfc3339(),
                session.updated_at.to_rfc3339(),
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn get_auth_session(
        &self,
        tenant_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<Option<AuthSessionInfo>> {
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT auth_session_id, tenant_id, account_id, platform, node_id, status, qr_image_base64, novnc_url, message, created_at, updated_at
                 FROM auth_sessions WHERE tenant_id = ?1 AND auth_session_id = ?2",
                params![tenant_id, auth_session_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, String>(9)?,
                        r.get::<_, String>(10)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((id, t, a, p, n, st, qr, vnc, msg, ca, ua)) => Ok(Some(AuthSessionInfo {
                auth_session_id: id,
                tenant_id: t,
                account_id: a,
                platform: p,
                node_id: n,
                status: parse_json_enum(&st)?,
                qr_image_base64: qr,
                novnc_url: vnc,
                message: msg,
                created_at: parse_dt(ca)?,
                updated_at: parse_dt(ua)?,
            })),
            None => Ok(None),
        }
    }

    async fn create_task(&self, task: &PublishTaskRecord) -> CoreResult<()> {
        let kind = enum_to_str(&task.kind)?;
        let status = enum_to_str(&task.status)?;
        let tier = task.execution_tier.as_ref().map(enum_to_str).transpose()?;
        let req = serde_json::to_string(&task.request_json)
            .map_err(|e| CoreError::Storage(format!("serialize request_json: {e}")))?;
        let res = task
            .result_json
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| CoreError::Storage(format!("serialize result_json: {e}")))?;
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO publish_tasks
             (task_id, tenant_id, account_id, platform, node_id, idempotency_key, kind, status, execution_tier, request_json, result_json, message, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                task.task_id,
                task.tenant_id,
                task.account_id,
                task.platform,
                task.node_id,
                task.idempotency_key,
                kind,
                status,
                tier,
                req,
                res,
                task.message,
                task.created_at.to_rfc3339(),
                task.updated_at.to_rfc3339(),
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn find_task_by_idempotency(
        &self,
        tenant_id: &str,
        idempotency_key: &str,
    ) -> CoreResult<Option<PublishTaskRecord>> {
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT task_id, tenant_id, account_id, platform, node_id, idempotency_key, kind, status, execution_tier, request_json, result_json, message, created_at, updated_at
                 FROM publish_tasks WHERE tenant_id = ?1 AND idempotency_key = ?2",
                params![tenant_id, idempotency_key],
                read_task_row,
            )
            .optional()
            .map_err(db_err)?;
        row.map(build_task_record).transpose()
    }

    async fn get_task(
        &self,
        tenant_id: &str,
        task_id: &str,
    ) -> CoreResult<Option<PublishTaskRecord>> {
        let conn = self.conn.lock().await;
        let row = conn
            .query_row(
                "SELECT task_id, tenant_id, account_id, platform, node_id, idempotency_key, kind, status, execution_tier, request_json, result_json, message, created_at, updated_at
                 FROM publish_tasks WHERE tenant_id = ?1 AND task_id = ?2",
                params![tenant_id, task_id],
                read_task_row,
            )
            .optional()
            .map_err(db_err)?;
        row.map(build_task_record).transpose()
    }

    async fn update_task_state(
        &self,
        task_id: &str,
        status: PublishTaskStatus,
        result_json: Option<&Value>,
        message: Option<&str>,
    ) -> CoreResult<()> {
        let status_str = enum_to_str(&status)?;
        let res = result_json
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| CoreError::Storage(format!("serialize result_json: {e}")))?;
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE publish_tasks
             SET status = ?2, result_json = COALESCE(?3, result_json), message = COALESCE(?4, message), updated_at = ?5
             WHERE task_id = ?1",
            params![task_id, status_str, res, message, now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    async fn list_tasks(
        &self,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<PublishTaskRecord>> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT task_id, tenant_id, account_id, platform, node_id, idempotency_key, kind, status, execution_tier, request_json, result_json, message, created_at, updated_at
                 FROM publish_tasks WHERE tenant_id = ?1 ORDER BY created_at DESC LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![tenant_id, limit as i64], read_task_row)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(build_task_record(row.map_err(db_err)?)?);
        }
        Ok(out)
    }
}

type TaskRowTuple = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
);

fn read_task_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRowTuple> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
    ))
}

fn build_task_record(row: TaskRowTuple) -> CoreResult<PublishTaskRecord> {
    let (
        task_id,
        tenant_id,
        account_id,
        platform,
        node_id,
        idempotency_key,
        kind,
        status,
        execution_tier,
        request_json,
        result_json,
        message,
        created_at,
        updated_at,
    ) = row;
    Ok(PublishTaskRecord {
        task_id,
        tenant_id,
        account_id,
        platform,
        node_id,
        idempotency_key,
        kind: parse_json_enum::<ContentKind>(&kind)?,
        status: parse_json_enum::<PublishTaskStatus>(&status)?,
        execution_tier: execution_tier
            .as_deref()
            .map(parse_json_enum::<ExecutionTier>)
            .transpose()?,
        request_json: serde_json::from_str(&request_json)
            .map_err(|e| CoreError::Storage(format!("bad request_json: {e}")))?,
        result_json: result_json
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|e| CoreError::Storage(format!("bad result_json: {e}")))?,
        message,
        created_at: parse_dt(created_at)?,
        updated_at: parse_dt(updated_at)?,
    })
}
