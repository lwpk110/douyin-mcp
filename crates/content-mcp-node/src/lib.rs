//! Execution node runtime connecting outbound via reverse WebSocket (ADR-0002).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use content_mcp_core::{
    ensure_private_dir, redact_sensitive, resolve_platform_alias, write_private_file, CoreError,
    CoreResult, ExecutionTier, MediaCache, NodeCapability, NodeMessage, PluginRegistry,
    SecretCipher, ServerMessage, TierExecutor, NODE_PROTOCOL_VERSION,
};
use content_mcp_declarative::PluginHotReloader;
use content_mcp_external_plugin::ExternalPluginManager;
use content_mcp_plugin_baijiahao::BaijiahaoPlugin;
use content_mcp_plugin_douyin::DouyinPlugin;
use content_mcp_plugin_wechat::{WechatChannelsPlugin, WechatMpOfficialConfig, WechatMpPlugin};
use content_mcp_plugin_xiaohongshu::XiaohongshuPlugin;
use futures::{SinkExt, StreamExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Message},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// Configuration for an execution node.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub server_ws_url: String,
    pub node_id: String,
    pub node_token: String,
    pub data_dir: PathBuf,
    pub heartbeat_interval: Duration,
    pub reconnect_backoff: Duration,
    pub supports_headed_browser: bool,
}

impl NodeConfig {
    pub fn default_data_dir() -> PathBuf {
        if let Some(proj) = directories::ProjectDirs::from("io", "douyin-mcp", "content-mcp-node") {
            proj.data_local_dir().to_path_buf()
        } else {
            std::env::temp_dir().join("content-mcp-node")
        }
    }
}

/// Encrypted per-account credential store (AES-256-GCM, `0600` file on Unix).
#[derive(Clone)]
pub struct CredentialStore {
    creds_dir: PathBuf,
    cipher: SecretCipher,
}

impl CredentialStore {
    pub fn open(data_dir: &Path) -> CoreResult<Self> {
        let creds_dir = data_dir.join("credentials");
        ensure_private_dir(&creds_dir)?;
        let cipher = SecretCipher::load_or_create(&data_dir.join("master.key"))?;
        Ok(Self { creds_dir, cipher })
    }

    pub fn save_secret(&self, platform: &str, account_id: &str, secret: &[u8]) -> CoreResult<()> {
        let enc = self.cipher.encrypt(secret)?;
        let path = self.secret_path(platform, account_id);
        write_private_file(&path, enc.as_bytes())
    }

    pub fn load_secret(&self, platform: &str, account_id: &str) -> CoreResult<Option<Vec<u8>>> {
        let path = self.secret_path(platform, account_id);
        if !path.exists() {
            return Ok(None);
        }
        let enc = std::fs::read_to_string(&path).map_err(|e| {
            CoreError::Security(format!("failed to read encrypted credential file: {e}"))
        })?;
        self.cipher.decrypt(&enc).map(Some)
    }

    fn secret_path(&self, platform: &str, account_id: &str) -> PathBuf {
        let safe_p: String = platform
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        let safe_a: String = account_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        self.creds_dir.join(format!("{safe_p}__{safe_a}.enc"))
    }
}

/// Runtime state shared inside a running execution node.
#[derive(Clone)]
pub struct NodeRuntime {
    pub config: NodeConfig,
    pub registry: PluginRegistry,
    pub media_cache: Arc<MediaCache>,
    pub credentials: CredentialStore,
    account_locks: Arc<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl NodeRuntime {
    /// Create a node runtime with all 5 default built-in platform plugins registered:
    /// `douyin`, `xiaohongshu`, `baijiahao`, `wechat_mp`, and `wechat_channels`.
    pub fn with_default_plugins(config: NodeConfig) -> CoreResult<Self> {
        ensure_private_dir(&config.data_dir)?;
        let media_cache = Arc::new(MediaCache::new(config.data_dir.join("media_cache"))?);
        let credentials = CredentialStore::open(&config.data_dir)?;
        let registry = PluginRegistry::new();
        let douyin = Arc::new(DouyinPlugin::with_default_driver(
            config.data_dir.clone(),
            Arc::clone(&media_cache),
        )?);
        let xiaohongshu = Arc::new(XiaohongshuPlugin::with_default_drivers(
            config.data_dir.clone(),
            Arc::clone(&media_cache),
        )?);
        let baijiahao = Arc::new(BaijiahaoPlugin::with_default_drivers(
            config.data_dir.clone(),
            Arc::clone(&media_cache),
        )?);
        let wechat_mp_cfg = load_wechat_mp_env_config();
        let wechat_mp = Arc::new(WechatMpPlugin::with_default_drivers(
            config.data_dir.clone(),
            Arc::clone(&media_cache),
            wechat_mp_cfg,
        )?);
        let wechat_channels = Arc::new(WechatChannelsPlugin::with_default_drivers(
            config.data_dir.clone(),
            Arc::clone(&media_cache),
        )?);
        registry.register_plugin(douyin)?;
        registry.register_plugin(xiaohongshu)?;
        registry.register_plugin(baijiahao)?;
        registry.register_plugin(wechat_mp)?;
        registry.register_plugin(wechat_channels)?;
        Ok(Self {
            config,
            registry,
            media_cache,
            credentials,
            account_locks: Arc::new(StdMutex::new(HashMap::new())),
        })
    }

    /// Create a node runtime with a custom [`PluginRegistry`] (used for tests and custom deployments).
    pub fn with_registry(config: NodeConfig, registry: PluginRegistry) -> CoreResult<Self> {
        ensure_private_dir(&config.data_dir)?;
        let media_cache = Arc::new(MediaCache::new(config.data_dir.join("media_cache"))?);
        let credentials = CredentialStore::open(&config.data_dir)?;
        Ok(Self {
            config,
            registry,
            media_cache,
            credentials,
            account_locks: Arc::new(StdMutex::new(HashMap::new())),
        })
    }

    /// Load declarative YAML/JSON plugins from `dir` into this node's registry and return
    /// a [`PluginHotReloader`] for periodic watching or manual reloads.
    pub fn load_declarative_dir(&self, dir: PathBuf) -> CoreResult<PluginHotReloader> {
        let reloader = PluginHotReloader::new(dir, self.registry.clone());
        let report = reloader.reload_now()?;
        info!(
            loaded = ?report.loaded,
            reloaded = ?report.reloaded,
            errors = ?report.errors,
            "node loaded declarative plugins"
        );
        Ok(reloader)
    }

    /// Mount external cross-language MCP plugins defined in a YAML/JSON config file.
    pub async fn load_external_plugins(
        &self,
        config_path: &Path,
    ) -> CoreResult<ExternalPluginManager> {
        let mgr = ExternalPluginManager::new();
        let mounted = mgr.mount_from_file(config_path, &self.registry).await?;
        info!(plugins = ?mounted, "node mounted external MCP plugins");
        Ok(mgr)
    }

    /// Compute advertised capability snapshot from registered plugins.
    pub fn capability(&self) -> NodeCapability {
        let descriptors = self.registry.list_descriptors();
        let platforms = descriptors.iter().map(|d| d.id.clone()).collect();
        let mut supported_tiers: Vec<ExecutionTier> = descriptors
            .iter()
            .flat_map(|d| d.supported_tiers.iter().copied())
            .collect();
        supported_tiers.sort();
        supported_tiers.dedup();
        let custom_tools = self.registry.list_all_tools();
        NodeCapability {
            platforms,
            supported_tiers,
            supports_headed_browser: self.config.supports_headed_browser,
            bound_accounts: Vec::new(),
            custom_tools,
        }
    }

    fn account_lock(&self, platform: &str, account_id: &str) -> Arc<AsyncMutex<()>> {
        let key = format!("{platform}:{account_id}");
        let mut map = self.account_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    /// Run the reverse WebSocket loop with automatic reconnect until `cancel` is triggered.
    pub async fn run_until_cancelled(&self, cancel: CancellationToken) {
        let mut backoff = self.config.reconnect_backoff;
        loop {
            if cancel.is_cancelled() {
                info!(node_id = %self.config.node_id, "node shutdown requested");
                break;
            }
            match self.connect_and_serve(cancel.clone()).await {
                Ok(()) => {
                    backoff = self.config.reconnect_backoff;
                    if cancel.is_cancelled() {
                        break;
                    }
                    warn!(
                        node_id = %self.config.node_id,
                        retry_ms = backoff.as_millis() as u64,
                        "control plane disconnected; reconnecting"
                    );
                }
                Err(err) => {
                    let safe_err = redact_sensitive(&err.to_string());
                    warn!(
                        node_id = %self.config.node_id,
                        error = %safe_err,
                        retry_ms = backoff.as_millis() as u64,
                        "reverse WS connection failed; backing off"
                    );
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    async fn connect_and_serve(&self, cancel: CancellationToken) -> CoreResult<()> {
        let mut req = self
            .config
            .server_ws_url
            .as_str()
            .into_client_request()
            .map_err(|e| CoreError::Protocol(format!("invalid ws url: {e}")))?;
        let auth_val = format!("Bearer {}", self.config.node_token);
        let header = HeaderValue::from_str(&auth_val)
            .map_err(|e| CoreError::Protocol(format!("invalid token header: {e}")))?;
        req.headers_mut().insert("authorization", header);

        let (ws_stream, _resp) = connect_async(req)
            .await
            .map_err(|e| CoreError::NodeUnavailable(format!("ws connect failed: {e}")))?;

        info!(
            node_id = %self.config.node_id,
            url = %self.config.server_ws_url,
            "connected to control plane reverse WS"
        );

        let (mut write, mut read) = ws_stream.split();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<NodeMessage>();

        let reg_msg = NodeMessage::Register {
            protocol_version: NODE_PROTOCOL_VERSION,
            node_id: self.config.node_id.clone(),
            capability: self.capability(),
        };
        let _ = out_tx.send(reg_msg);

        let writer_task = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let Ok(json) = serde_json::to_string(&msg) else {
                    continue;
                };
                if write.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        });

        let mut hb_interval = tokio::time::interval(self.config.heartbeat_interval);
        hb_interval.tick().await;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    break;
                }
                _ = hb_interval.tick() => {
                    let _ = out_tx.send(NodeMessage::Heartbeat {
                        node_id: self.config.node_id.clone(),
                    });
                }
                incoming = read.next() => {
                    let Some(frame) = incoming else {
                        break;
                    };
                    let frame = match frame {
                        Ok(f) => f,
                        Err(e) => {
                            error!(error = %redact_sensitive(&e.to_string()), "ws read error");
                            break;
                        }
                    };
                    match frame {
                        Message::Text(text) => {
                            match serde_json::from_str::<ServerMessage>(&text) {
                                Ok(server_msg) => {
                                    let rt = self.clone();
                                    let tx = out_tx.clone();
                                    tokio::spawn(async move {
                                        rt.handle_server_message(server_msg, tx).await;
                                    });
                                }
                                Err(e) => {
                                    warn!(error = %e, "ignoring malformed server ws message");
                                }
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }

        drop(out_tx);
        let _ = writer_task.await;
        Ok(())
    }

    async fn handle_server_message(
        &self,
        msg: ServerMessage,
        tx: tokio::sync::mpsc::UnboundedSender<NodeMessage>,
    ) {
        match msg {
            ServerMessage::Registered { node_id, .. } => {
                info!(node_id = %node_id, "node registration acknowledged");
            }
            ServerMessage::HeartbeatAck => {}
            ServerMessage::AuthStart {
                request_id,
                tenant_id,
                account_id,
                platform,
                auth_session_id,
            } => {
                let canonical = resolve_platform_alias(&platform);
                let lock = self.account_lock(canonical, &account_id);
                let _guard = lock.lock().await;
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => {
                        match plugin
                            .start_auth(
                                &tenant_id,
                                &account_id,
                                &self.config.node_id,
                                &auth_session_id,
                            )
                            .await
                        {
                            Ok(session) => NodeMessage::AuthResult {
                                request_id,
                                session: Some(session),
                                error: None,
                            },
                            Err(e) => NodeMessage::AuthResult {
                                request_id,
                                session: None,
                                error: Some(redact_sensitive(&e.to_string())),
                            },
                        }
                    }
                    None => NodeMessage::AuthResult {
                        request_id,
                        session: None,
                        error: Some(format!("platform plugin '{platform}' not loaded on node")),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::AuthStatusQuery {
                request_id,
                platform,
                auth_session_id,
            } => {
                let canonical = resolve_platform_alias(&platform);
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => match plugin.auth_status(&auth_session_id).await {
                        Ok(session) => NodeMessage::AuthResult {
                            request_id,
                            session: Some(session),
                            error: None,
                        },
                        Err(e) => NodeMessage::AuthResult {
                            request_id,
                            session: None,
                            error: Some(redact_sensitive(&e.to_string())),
                        },
                    },
                    None => NodeMessage::AuthResult {
                        request_id,
                        session: None,
                        error: Some(format!("platform plugin '{platform}' not loaded on node")),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::TaskDispatch {
                request_id,
                task_id,
                request,
            } => {
                let canonical = resolve_platform_alias(&request.platform);
                let lock = self.account_lock(canonical, &request.account_id);
                let _guard = lock.lock().await;
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => {
                        match TierExecutor::execute_publish(plugin.as_ref(), &task_id, &request)
                            .await
                        {
                            Ok(outcome) => NodeMessage::TaskResult {
                                request_id,
                                result: Some(outcome.result),
                                error: None,
                            },
                            Err(e) => NodeMessage::TaskResult {
                                request_id,
                                result: None,
                                error: Some(redact_sensitive(&e.to_string())),
                            },
                        }
                    }
                    None => NodeMessage::TaskResult {
                        request_id,
                        result: None,
                        error: Some(format!(
                            "platform plugin '{}' not loaded on node",
                            request.platform
                        )),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::TaskResume {
                request_id,
                platform,
                account_id,
                task_id,
            } => {
                let canonical = resolve_platform_alias(&platform);
                let lock = self.account_lock(canonical, &account_id);
                let _guard = lock.lock().await;
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => match plugin.resume_publish(&task_id).await {
                        Ok(result) => NodeMessage::TaskResult {
                            request_id,
                            result: Some(result),
                            error: None,
                        },
                        Err(e) => NodeMessage::TaskResult {
                            request_id,
                            result: None,
                            error: Some(redact_sensitive(&e.to_string())),
                        },
                    },
                    None => NodeMessage::TaskResult {
                        request_id,
                        result: None,
                        error: Some(format!("platform plugin '{platform}' not loaded on node")),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::TaskCancel {
                request_id,
                platform,
                account_id,
                task_id,
            } => {
                let canonical = resolve_platform_alias(&platform);
                let lock = self.account_lock(canonical, &account_id);
                let _guard = lock.lock().await;
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => match plugin.cancel_publish(&task_id).await {
                        Ok(result) => NodeMessage::TaskResult {
                            request_id,
                            result: Some(result),
                            error: None,
                        },
                        Err(e) => NodeMessage::TaskResult {
                            request_id,
                            result: None,
                            error: Some(redact_sensitive(&e.to_string())),
                        },
                    },
                    None => NodeMessage::TaskResult {
                        request_id,
                        result: None,
                        error: Some(format!("platform plugin '{platform}' not loaded on node")),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::CustomToolInvoke {
                request_id,
                platform,
                tool_name,
                args,
            } => {
                let canonical = resolve_platform_alias(&platform);
                let resp = match self.registry.get_plugin(canonical) {
                    Some(plugin) => match plugin.call_custom_tool(&tool_name, args).await {
                        Ok(value) => NodeMessage::CustomToolResult {
                            request_id,
                            value: Some(value),
                            error: None,
                        },
                        Err(e) => NodeMessage::CustomToolResult {
                            request_id,
                            value: None,
                            error: Some(redact_sensitive(&e.to_string())),
                        },
                    },
                    None => NodeMessage::CustomToolResult {
                        request_id,
                        value: None,
                        error: Some(format!("platform plugin '{platform}' not loaded on node")),
                    },
                };
                let _ = tx.send(resp);
            }
            ServerMessage::Error { message } => {
                warn!(message = %redact_sensitive(&message), "control plane error message");
            }
        }
    }
}

fn load_wechat_mp_env_config() -> Option<WechatMpOfficialConfig> {
    let app_id = std::env::var("WECHAT_MP_APP_ID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let app_secret = std::env::var("WECHAT_MP_APP_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let access_token = std::env::var("WECHAT_MP_ACCESS_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty());
    if app_id.is_none() && app_secret.is_none() && access_token.is_none() {
        return None;
    }
    let api_base_url = std::env::var("WECHAT_MP_API_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://api.weixin.qq.com".to_string());
    Some(WechatMpOfficialConfig {
        app_id,
        app_secret,
        access_token,
        api_base_url,
    })
}
