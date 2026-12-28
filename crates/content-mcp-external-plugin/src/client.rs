use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use content_mcp_core::{redact_sensitive, CoreError, CoreResult};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

/// Discovered tool metadata returned by an external MCP server's `tools/list`.
#[derive(Debug, Clone)]
pub struct DiscoveredTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Abstract MCP JSON-RPC client transport (stdio or Streamable HTTP).
#[async_trait]
pub trait ExternalMcpClient: Send + Sync {
    async fn list_tools(&self) -> CoreResult<Vec<DiscoveredTool>>;
    async fn call_tool(&self, name: &str, args: Value) -> CoreResult<Value>;
    async fn shutdown(&self) -> CoreResult<()> {
        Ok(())
    }
}

struct StdioProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Stdio subprocess MCP client speaking newline-delimited JSON-RPC 2.0.
/// Supports lifecycle management, request timeouts, and automatic restart on crash/EOF.
pub struct StdioMcpClient {
    plugin_id: String,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    timeout: Duration,
    auto_restart: bool,
    next_id: AtomicU64,
    proc: Arc<Mutex<Option<StdioProcess>>>,
}

impl StdioMcpClient {
    pub fn new(
        plugin_id: String,
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
        timeout: Duration,
        auto_restart: bool,
    ) -> Self {
        Self {
            plugin_id,
            command,
            args,
            env,
            cwd,
            timeout,
            auto_restart,
            next_id: AtomicU64::new(1),
            proc: Arc::new(Mutex::new(None)),
        }
    }

    async fn spawn_and_initialize(&self) -> CoreResult<StdioProcess> {
        let mut cmd = Command::new(&self.command);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }

        let mut child = cmd.spawn().map_err(|e| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: format!("failed to spawn stdio MCP process '{}': {e}", self.command),
        })?;
        let stdin = child.stdin.take().ok_or_else(|| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: "child stdin pipe unavailable".into(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: "child stdout pipe unavailable".into(),
        })?;

        let mut proc = StdioProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        };

        let init_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "content-mcp-external-plugin",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let _ = self.send_and_read(&mut proc, &init_req, init_id).await?;

        let notify = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let line = format!("{}\n", notify);
        let _ = proc.stdin.write_all(line.as_bytes()).await;
        let _ = proc.stdin.flush().await;

        Ok(proc)
    }

    async fn send_and_read(
        &self,
        proc: &mut StdioProcess,
        req: &Value,
        expected_id: u64,
    ) -> CoreResult<Value> {
        let mut line = serde_json::to_string(req).map_err(|e| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: format!("serialize json-rpc failed: {e}"),
        })?;
        line.push('\n');

        tokio::time::timeout(self.timeout, async {
            proc.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| CoreError::Plugin {
                    plugin: self.plugin_id.clone(),
                    message: format!("write to stdio MCP failed: {e}"),
                })?;
            proc.stdin.flush().await.map_err(|e| CoreError::Plugin {
                plugin: self.plugin_id.clone(),
                message: format!("flush to stdio MCP failed: {e}"),
            })?;

            let mut buf = String::new();
            loop {
                buf.clear();
                let n = proc
                    .stdout
                    .read_line(&mut buf)
                    .await
                    .map_err(|e| CoreError::Plugin {
                        plugin: self.plugin_id.clone(),
                        message: format!("read from stdio MCP failed: {e}"),
                    })?;
                if n == 0 {
                    return Err(CoreError::Plugin {
                        plugin: self.plugin_id.clone(),
                        message: "stdio MCP process closed stdout (EOF)".into(),
                    });
                }
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    if let Some(err) = val.get("error") {
                        return Err(CoreError::Plugin {
                            plugin: self.plugin_id.clone(),
                            message: redact_sensitive(&err.to_string()),
                        });
                    }
                    return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        })
        .await
        .map_err(|_| {
            CoreError::Timeout(format!(
                "stdio MCP plugin '{}' request timed out after {:?}",
                self.plugin_id, self.timeout
            ))
        })?
    }

    async fn rpc(&self, method: &str, params: Value) -> CoreResult<Value> {
        let mut guard = self.proc.lock().await;
        if guard.is_none() {
            *guard = Some(self.spawn_and_initialize().await?);
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let proc = guard.as_mut().expect("spawned above");
        match self.send_and_read(proc, &req, id).await {
            Ok(result) => Ok(result),
            Err(err) if self.auto_restart => {
                tracing::warn!(
                    plugin = %self.plugin_id,
                    error = %redact_sensitive(&err.to_string()),
                    "stdio MCP plugin call failed; restarting child process once"
                );
                if let Some(mut old) = guard.take() {
                    let _ = old.child.kill().await;
                }
                let mut fresh = self.spawn_and_initialize().await?;
                let retry_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let retry_req = json!({
                    "jsonrpc": "2.0",
                    "id": retry_id,
                    "method": method,
                    "params": params,
                });
                let result = self.send_and_read(&mut fresh, &retry_req, retry_id).await?;
                *guard = Some(fresh);
                Ok(result)
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl ExternalMcpClient for StdioMcpClient {
    async fn list_tools(&self) -> CoreResult<Vec<DiscoveredTool>> {
        let result = self.rpc("tools/list", json!({})).await?;
        Ok(parse_tools_list(&result))
    }

    async fn call_tool(&self, name: &str, args: Value) -> CoreResult<Value> {
        self.rpc(
            "tools/call",
            json!({
                "name": name,
                "arguments": args,
            }),
        )
        .await
    }

    async fn shutdown(&self) -> CoreResult<()> {
        let mut guard = self.proc.lock().await;
        if let Some(mut proc) = guard.take() {
            let _ = proc.child.kill().await;
        }
        Ok(())
    }
}

/// Streamable HTTP MCP client supporting JSON and SSE (`data: ...`) responses.
pub struct HttpMcpClient {
    plugin_id: String,
    url: String,
    headers: BTreeMap<String, String>,
    timeout: Duration,
    client: reqwest::Client,
    session_id: Arc<Mutex<Option<String>>>,
    initialized: Arc<Mutex<bool>>,
    next_id: AtomicU64,
}

impl HttpMcpClient {
    pub fn new(
        plugin_id: String,
        url: String,
        headers: BTreeMap<String, String>,
        timeout: Duration,
    ) -> Self {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            plugin_id,
            url,
            headers,
            timeout,
            client,
            session_id: Arc::new(Mutex::new(None)),
            initialized: Arc::new(Mutex::new(false)),
            next_id: AtomicU64::new(1),
        }
    }

    async fn ensure_initialized(&self) -> CoreResult<()> {
        let mut init = self.initialized.lock().await;
        if *init {
            return Ok(());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "content-mcp-external-plugin",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let _ = self.post_json_rpc(&req).await?;
        *init = true;
        Ok(())
    }

    async fn post_json_rpc(&self, body: &Value) -> CoreResult<Value> {
        let mut builder = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (k, v) in &self.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.lock().await.as_ref() {
            builder = builder.header("Mcp-Session-Id", sid.as_str());
        }

        let resp = builder.json(body).send().await.map_err(|e| {
            let safe = redact_sensitive(&e.to_string());
            if e.is_timeout() {
                CoreError::Timeout(format!(
                    "HTTP MCP plugin '{}' timed out after {:?}: {safe}",
                    self.plugin_id, self.timeout
                ))
            } else {
                CoreError::Plugin {
                    plugin: self.plugin_id.clone(),
                    message: format!("HTTP MCP request failed: {safe}"),
                }
            }
        })?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }

        let status = resp.status();
        let text = resp.text().await.map_err(|e| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: format!("failed reading HTTP MCP body: {e}"),
        })?;

        if !status.is_success() {
            return Err(CoreError::Plugin {
                plugin: self.plugin_id.clone(),
                message: format!("HTTP MCP returned {status}: {}", redact_sensitive(&text)),
            });
        }

        let val = parse_json_or_sse(&text).ok_or_else(|| CoreError::Plugin {
            plugin: self.plugin_id.clone(),
            message: format!(
                "invalid HTTP MCP JSON/SSE payload: {}",
                redact_sensitive(&text)
            ),
        })?;

        if let Some(err) = val.get("error") {
            return Err(CoreError::Plugin {
                plugin: self.plugin_id.clone(),
                message: redact_sensitive(&err.to_string()),
            });
        }
        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    }
}

#[async_trait]
impl ExternalMcpClient for HttpMcpClient {
    async fn list_tools(&self) -> CoreResult<Vec<DiscoveredTool>> {
        self.ensure_initialized().await?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/list",
            "params": {}
        });
        let result = self.post_json_rpc(&req).await?;
        Ok(parse_tools_list(&result))
    }

    async fn call_tool(&self, name: &str, args: Value) -> CoreResult<Value> {
        self.ensure_initialized().await?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args,
            }
        });
        self.post_json_rpc(&req).await
    }
}

fn parse_tools_list(result: &Value) -> Vec<DiscoveredTool> {
    let Some(arr) = result.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|t| {
            let name = t.get("name")?.as_str()?.to_string();
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let input_schema = t
                .get("inputSchema")
                .or_else(|| t.get("input_schema"))
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(DiscoveredTool {
                name,
                description,
                input_schema,
            })
        })
        .collect()
}

fn parse_json_or_sse(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let mut last_json = None;
    for line in trimmed.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let payload = data.trim();
            if !payload.is_empty() && payload != "[DONE]" {
                if let Ok(v) = serde_json::from_str::<Value>(payload) {
                    last_json = Some(v);
                }
            }
        }
    }
    last_json
}
