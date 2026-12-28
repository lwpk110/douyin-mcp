use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use content_mcp_core::{
    redact_sensitive, resolve_platform_alias, AuthSessionInfo, ContentPublishRequest,
    ContentPublishResult, CoreError, CoreResult, NodeCapability, NodeMessage, NodeStatus,
    ServerMessage, NODE_PROTOCOL_VERSION,
};
use content_mcp_storage::Storage;
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, RwLock};
use tracing::{info, warn};
use uuid::Uuid;

struct PendingReply {
    sender: PendingSender,
}

enum PendingSender {
    Auth(oneshot::Sender<Result<AuthSessionInfo, String>>),
    Task(oneshot::Sender<Result<ContentPublishResult, String>>),
    CustomTool(oneshot::Sender<Result<Value, String>>),
}

struct LiveNode {
    capability: NodeCapability,
    tx: mpsc::UnboundedSender<ServerMessage>,
}

/// Control-plane reverse WebSocket hub managing live nodes, heartbeats,
/// account-to-node affinity routing, and per-account serial execution locks.
#[derive(Clone)]
pub struct NodeHub {
    storage: Arc<dyn Storage>,
    nodes: Arc<RwLock<HashMap<String, LiveNode>>>,
    pending: Arc<RwLock<HashMap<String, PendingReply>>>,
    account_locks: Arc<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    request_timeout: Duration,
}

impl NodeHub {
    pub fn new(storage: Arc<dyn Storage>) -> Self {
        Self {
            storage,
            nodes: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(RwLock::new(HashMap::new())),
            account_locks: Arc::new(StdMutex::new(HashMap::new())),
            request_timeout: Duration::from_secs(60),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn account_lock(
        &self,
        tenant_id: &str,
        platform: &str,
        account_id: &str,
    ) -> Arc<AsyncMutex<()>> {
        let key = format!("{tenant_id}:{platform}:{account_id}");
        let mut map = self.account_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    pub async fn online_node_ids(&self) -> Vec<String> {
        self.nodes.read().await.keys().cloned().collect()
    }

    /// Pick an online node supporting `platform`, preferring explicit `requested_node_id`.
    pub async fn select_node(
        &self,
        platform: &str,
        requested_node_id: Option<&str>,
    ) -> CoreResult<String> {
        let canonical = resolve_platform_alias(platform);
        let nodes = self.nodes.read().await;
        if let Some(id) = requested_node_id {
            let live = nodes.get(id).ok_or_else(|| {
                CoreError::NodeUnavailable(format!("bound node '{id}' is currently offline"))
            })?;
            if !live.capability.platforms.iter().any(|p| p == canonical) {
                return Err(CoreError::Unsupported(format!(
                    "node '{id}' does not support platform '{canonical}'"
                )));
            }
            return Ok(id.to_string());
        }
        nodes
            .iter()
            .find(|(_, n)| n.capability.platforms.iter().any(|p| p == canonical))
            .map(|(id, _)| id.clone())
            .ok_or_else(|| {
                CoreError::NodeUnavailable(format!(
                    "no online execution node supports platform '{canonical}'"
                ))
            })
    }

    /// Find any online node advertising `tool_name`.
    pub async fn find_node_for_tool(&self, tool_name: &str) -> Option<(String, String)> {
        let nodes = self.nodes.read().await;
        for (node_id, live) in nodes.iter() {
            if let Some(tool) = live
                .capability
                .custom_tools
                .iter()
                .find(|t| t.name == tool_name)
            {
                return Some((node_id.clone(), tool.platform.clone()));
            }
        }
        None
    }

    /// Collect dynamic tool descriptors advertised by all online execution nodes.
    pub async fn list_node_tools(&self) -> Vec<content_mcp_core::ToolDescriptor> {
        let nodes = self.nodes.read().await;
        nodes
            .values()
            .flat_map(|live| live.capability.custom_tools.iter().cloned())
            .collect()
    }

    pub async fn dispatch_auth_start(
        &self,
        node_id: &str,
        tenant_id: &str,
        account_id: &str,
        platform: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::Auth(tx),
            },
        );
        let msg = ServerMessage::AuthStart {
            request_id: request_id.clone(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: platform.to_string(),
            auth_session_id: auth_session_id.to_string(),
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        self.await_auth(request_id, rx).await
    }

    pub async fn dispatch_auth_status(
        &self,
        node_id: &str,
        platform: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::Auth(tx),
            },
        );
        let msg = ServerMessage::AuthStatusQuery {
            request_id: request_id.clone(),
            platform: platform.to_string(),
            auth_session_id: auth_session_id.to_string(),
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        self.await_auth(request_id, rx).await
    }

    pub async fn dispatch_publish(
        &self,
        node_id: &str,
        task_id: &str,
        request: ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::Task(tx),
            },
        );
        let msg = ServerMessage::TaskDispatch {
            request_id: request_id.clone(),
            task_id: task_id.to_string(),
            request: Box::new(request),
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        self.await_task(request_id, rx).await
    }

    pub async fn dispatch_resume(
        &self,
        node_id: &str,
        platform: &str,
        account_id: &str,
        task_id: &str,
    ) -> CoreResult<ContentPublishResult> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::Task(tx),
            },
        );
        let msg = ServerMessage::TaskResume {
            request_id: request_id.clone(),
            platform: platform.to_string(),
            account_id: account_id.to_string(),
            task_id: task_id.to_string(),
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        self.await_task(request_id, rx).await
    }

    pub async fn dispatch_cancel(
        &self,
        node_id: &str,
        platform: &str,
        account_id: &str,
        task_id: &str,
    ) -> CoreResult<ContentPublishResult> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::Task(tx),
            },
        );
        let msg = ServerMessage::TaskCancel {
            request_id: request_id.clone(),
            platform: platform.to_string(),
            account_id: account_id.to_string(),
            task_id: task_id.to_string(),
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        self.await_task(request_id, rx).await
    }

    pub async fn dispatch_custom_tool(
        &self,
        node_id: &str,
        platform: &str,
        tool_name: &str,
        args: Value,
    ) -> CoreResult<Value> {
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.write().await.insert(
            request_id.clone(),
            PendingReply {
                sender: PendingSender::CustomTool(tx),
            },
        );
        let msg = ServerMessage::CustomToolInvoke {
            request_id: request_id.clone(),
            platform: platform.to_string(),
            tool_name: tool_name.to_string(),
            args,
        };
        if let Err(e) = self.send_to_node(node_id, msg).await {
            self.pending.write().await.remove(&request_id);
            return Err(e);
        }
        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(e))) => Err(CoreError::Plugin {
                plugin: platform.to_string(),
                message: e,
            }),
            Ok(Err(_)) => Err(CoreError::NodeUnavailable(
                "node dropped reply channel".into(),
            )),
            Err(_) => {
                self.pending.write().await.remove(&request_id);
                Err(CoreError::Timeout(format!(
                    "custom tool '{tool_name}' timed out"
                )))
            }
        }
    }

    async fn send_to_node(&self, node_id: &str, msg: ServerMessage) -> CoreResult<()> {
        let nodes = self.nodes.read().await;
        let node = nodes.get(node_id).ok_or_else(|| {
            CoreError::NodeUnavailable(format!("node '{node_id}' is not connected"))
        })?;
        node.tx.send(msg).map_err(|_| {
            CoreError::NodeUnavailable(format!("node '{node_id}' send channel closed"))
        })
    }

    async fn await_auth(
        &self,
        request_id: String,
        rx: oneshot::Receiver<Result<AuthSessionInfo, String>>,
    ) -> CoreResult<AuthSessionInfo> {
        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(Ok(s))) => Ok(s),
            Ok(Ok(Err(e))) => Err(CoreError::Plugin {
                plugin: "auth".into(),
                message: e,
            }),
            Ok(Err(_)) => Err(CoreError::NodeUnavailable("node dropped auth reply".into())),
            Err(_) => {
                self.pending.write().await.remove(&request_id);
                Err(CoreError::Timeout("auth request timed out".into()))
            }
        }
    }

    async fn await_task(
        &self,
        request_id: String,
        rx: oneshot::Receiver<Result<ContentPublishResult, String>>,
    ) -> CoreResult<ContentPublishResult> {
        match tokio::time::timeout(self.request_timeout, rx).await {
            Ok(Ok(Ok(r))) => Ok(r),
            Ok(Ok(Err(e))) => Err(CoreError::Plugin {
                plugin: "publish".into(),
                message: e,
            }),
            Ok(Err(_)) => Err(CoreError::NodeUnavailable("node dropped task reply".into())),
            Err(_) => {
                self.pending.write().await.remove(&request_id);
                Err(CoreError::Timeout("publish task dispatch timed out".into()))
            }
        }
    }

    /// Handle one upgraded reverse WebSocket connection from an execution node.
    pub async fn handle_socket(self, socket: WebSocket) {
        let (mut write, mut read) = socket.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();

        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let Ok(json) = serde_json::to_string(&msg) else {
                    continue;
                };
                if write.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        });

        let mut registered_node_id: Option<String> = None;

        while let Some(frame) = read.next().await {
            let Ok(frame) = frame else {
                break;
            };
            let Message::Text(text) = frame else {
                if matches!(frame, Message::Close(_)) {
                    break;
                }
                continue;
            };
            let msg = match serde_json::from_str::<NodeMessage>(&text) {
                Ok(m) => m,
                Err(e) => {
                    warn!(error = %e, "ignoring malformed node message");
                    let _ = out_tx.send(ServerMessage::Error {
                        message: format!("malformed message: {e}"),
                    });
                    continue;
                }
            };

            match msg {
                NodeMessage::Register {
                    protocol_version,
                    node_id,
                    capability,
                } => {
                    if protocol_version != NODE_PROTOCOL_VERSION {
                        let _ = out_tx.send(ServerMessage::Error {
                            message: format!(
                                "protocol version mismatch: expected {NODE_PROTOCOL_VERSION}, got {protocol_version}"
                            ),
                        });
                        break;
                    }
                    if let Err(e) = self.storage.upsert_node(&node_id, &capability).await {
                        warn!(node_id = %node_id, error = %e, "failed to persist node registration");
                    }
                    self.nodes.write().await.insert(
                        node_id.clone(),
                        LiveNode {
                            capability,
                            tx: out_tx.clone(),
                        },
                    );
                    registered_node_id = Some(node_id.clone());
                    info!(node_id = %node_id, "execution node registered");
                    let _ = out_tx.send(ServerMessage::Registered {
                        protocol_version: NODE_PROTOCOL_VERSION,
                        node_id,
                    });
                }
                NodeMessage::Heartbeat { node_id } => {
                    let _ = self.storage.touch_node_heartbeat(&node_id).await;
                    let _ = out_tx.send(ServerMessage::HeartbeatAck);
                }
                NodeMessage::AuthResult {
                    request_id,
                    session,
                    error,
                } => {
                    if let Some(reply) = self.pending.write().await.remove(&request_id) {
                        if let PendingSender::Auth(tx) = reply.sender {
                            let res = match (session, error) {
                                (Some(s), _) => Ok(s),
                                (_, Some(e)) => Err(e),
                                (None, None) => Err("empty auth result from node".into()),
                            };
                            let _ = tx.send(res);
                        }
                    }
                }
                NodeMessage::TaskProgress {
                    task_id,
                    status,
                    message,
                } => {
                    let _ = self
                        .storage
                        .update_task_state(
                            &task_id,
                            status,
                            None,
                            Some(&redact_sensitive(&message)),
                        )
                        .await;
                }
                NodeMessage::TaskResult {
                    request_id,
                    result,
                    error,
                } => {
                    if let Some(reply) = self.pending.write().await.remove(&request_id) {
                        if let PendingSender::Task(tx) = reply.sender {
                            let res = match (result, error) {
                                (Some(r), _) => Ok(r),
                                (_, Some(e)) => Err(e),
                                (None, None) => Err("empty task result from node".into()),
                            };
                            let _ = tx.send(res);
                        }
                    }
                }
                NodeMessage::CustomToolResult {
                    request_id,
                    value,
                    error,
                } => {
                    if let Some(reply) = self.pending.write().await.remove(&request_id) {
                        if let PendingSender::CustomTool(tx) = reply.sender {
                            let res = match (value, error) {
                                (Some(v), _) => Ok(v),
                                (_, Some(e)) => Err(e),
                                (None, None) => Err("empty custom tool result from node".into()),
                            };
                            let _ = tx.send(res);
                        }
                    }
                }
                NodeMessage::Error { message } => {
                    warn!(message = %redact_sensitive(&message), "node reported error");
                }
            }
        }

        if let Some(node_id) = registered_node_id {
            self.nodes.write().await.remove(&node_id);
            let _ = self
                .storage
                .set_node_status(&node_id, NodeStatus::Offline)
                .await;
            info!(node_id = %node_id, "execution node disconnected");
        }
        drop(out_tx);
        let _ = writer.await;
    }
}
