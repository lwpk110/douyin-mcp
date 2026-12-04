use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path as AxumPath, State},
    http::{header, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use douyin_mcp_common::OFFICIAL_CLI_GUIDE_URL;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::cli::{extract_log_id, CliError, CliRunner};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthStatusSummary {
    pub authenticated: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthLoginOutcome {
    pub status: String,
    pub authenticated: bool,
    pub official_guide_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr_image_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_id: Option<String>,
    #[serde(skip_serializing)]
    pub qr_png_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EphemeralStatusPayload {
    status: String,
    authenticated: bool,
    expires_at: Option<String>,
    message: String,
    log_id: Option<String>,
}

struct EphemeralQrServerState {
    nonce: String,
    png_bytes: Vec<u8>,
    status: RwLock<EphemeralStatusPayload>,
}

struct ActiveLoginSession {
    cancel: CancellationToken,
    server_task: JoinHandle<()>,
    poller_task: JoinHandle<()>,
}

impl ActiveLoginSession {
    async fn shutdown(self) {
        self.cancel.cancel();
        let _ = self.poller_task.await;
        let _ = self.server_task.await;
    }
}

/// Manages dual-channel Douyin QR login and serializes polling via `poll_lock`.
pub struct AuthManager {
    runner: Arc<CliRunner>,
    no_browser: bool,
    poll_lock: Arc<Mutex<()>>,
    active_session: Arc<Mutex<Option<ActiveLoginSession>>>,
}

impl AuthManager {
    pub fn new(runner: Arc<CliRunner>, no_browser: bool) -> Self {
        Self {
            runner,
            no_browser,
            poll_lock: Arc::new(Mutex::new(())),
            active_session: Arc::new(Mutex::new(None)),
        }
    }

    /// Run `auth status` and return sanitized non-secret fields only.
    pub async fn status(&self) -> Result<AuthStatusSummary, CliError> {
        let out = self.runner.run_json(["auth", "status"]).await?;
        let json = out.json.unwrap_or(Value::Null);
        Ok(parse_auth_status(&json, out.log_id, out.stderr_warnings))
    }

    /// Run `auth login --begin`.
    /// - If already authenticated (`status == "success"`), returns immediately with no HTTP server.
    /// - If pending (`status == "pending"`), reads PNG bytes, spawns ephemeral `127.0.0.1:0`
    ///   `/login/<nonce>` server, starts serial background poller, and returns PNG + metadata.
    pub async fn login(&self) -> Result<AuthLoginOutcome, CliError> {
        self.stop_active_session().await;

        let out = self.runner.run_json(["auth", "login", "--begin"]).await?;
        let json = out.json.unwrap_or(Value::Null);
        let status_str = json_str(&json, "status")
            .unwrap_or_else(|| "unknown".to_string())
            .to_ascii_lowercase();

        if status_str == "success" || status_str == "authenticated" {
            return Ok(AuthLoginOutcome {
                status: "success".to_string(),
                authenticated: true,
                official_guide_url: OFFICIAL_CLI_GUIDE_URL.to_string(),
                qr_url: None,
                qr_image_path: None,
                expires_at: json_str(&json, "expires_at"),
                retry_after_seconds: None,
                log_id: out.log_id,
                qr_png_base64: None,
                stderr_warnings: out.stderr_warnings,
            });
        }

        if status_str != "pending" {
            let err_msg = json_str(&json, "err_msg")
                .or_else(|| json_str(&json, "message"))
                .unwrap_or_else(|| format!("unexpected auth login --begin status '{status_str}'"));
            return Err(CliError::ExecutionFailed(err_msg));
        }

        let qr_image_path = json_str(&json, "qr_image_path").ok_or_else(|| {
            CliError::ExecutionFailed(
                "auth login --begin returned pending without qr_image_path".to_string(),
            )
        })?;
        let png_bytes = tokio::fs::read(&qr_image_path).await.map_err(|e| {
            CliError::ExecutionFailed(format!("failed to read QR PNG file '{qr_image_path}': {e}"))
        })?;
        if !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(CliError::ExecutionFailed(format!(
                "QR file '{qr_image_path}' is not a valid PNG image"
            )));
        }

        let qr_png_base64 = STANDARD.encode(&png_bytes);
        let expires_at = json_str(&json, "expires_at");
        let retry_after_seconds = json_f64(&json, "retry_after_seconds").unwrap_or(2.0);
        let nonce = Uuid::new_v4().simple().to_string(); // 128-bit lowercase hex

        let state = Arc::new(EphemeralQrServerState {
            nonce: nonce.clone(),
            png_bytes,
            status: RwLock::new(EphemeralStatusPayload {
                status: "pending".to_string(),
                authenticated: false,
                expires_at: expires_at.clone(),
                message: "请使用抖音 App 扫码完成授权登录".to_string(),
                log_id: out.log_id.clone(),
            }),
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            CliError::ExecutionFailed(format!("failed to bind ephemeral QR HTTP server: {e}"))
        })?;
        let addr = listener.local_addr().map_err(|e| {
            CliError::ExecutionFailed(format!("failed to inspect QR server addr: {e}"))
        })?;
        let qr_url = format!("http://{addr}/login/{nonce}");

        let cancel = CancellationToken::new();
        let router = Router::new()
            .route("/login/{nonce}", get(qr_page_handler))
            .route("/login/{nonce}/qr.png", get(qr_png_handler))
            .route("/login/{nonce}/status", get(qr_status_handler))
            .with_state(state.clone());

        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    server_cancel.cancelled_owned().await;
                })
                .await;
        });

        let poller_task = self.spawn_poller(
            state,
            cancel.clone(),
            retry_after_seconds,
            expires_at.clone(),
        );

        {
            let mut slot = self.active_session.lock().await;
            *slot = Some(ActiveLoginSession {
                cancel,
                server_task,
                poller_task,
            });
        }

        if !self.no_browser {
            open_browser_best_effort(&qr_url);
        }

        Ok(AuthLoginOutcome {
            status: "pending".to_string(),
            authenticated: false,
            official_guide_url: OFFICIAL_CLI_GUIDE_URL.to_string(),
            qr_url: Some(qr_url),
            qr_image_path: Some(PathBuf::from(&qr_image_path).display().to_string()),
            expires_at,
            retry_after_seconds: Some(retry_after_seconds),
            log_id: out.log_id,
            qr_png_base64: Some(qr_png_base64),
            stderr_warnings: out.stderr_warnings,
        })
    }

    /// Manually check `auth login --complete` once under the shared `poll_lock`.
    /// Automatically stops any active ephemeral QR server once login succeeds or expires.
    pub async fn complete(&self) -> Result<AuthStatusSummary, CliError> {
        let summary = {
            let _guard = self.poll_lock.lock().await;
            let out = self
                .runner
                .run_json(["auth", "login", "--complete"])
                .await?;
            let json = out.json.unwrap_or(Value::Null);
            parse_complete_status(&json, out.log_id, out.stderr_warnings)
        };

        if summary.authenticated || summary.status == "expired" || summary.status == "failed" {
            self.stop_active_session().await;
        }
        Ok(summary)
    }

    /// Run `auth logout` and tear down any ephemeral QR HTTP server.
    pub async fn logout(&self) -> Result<Value, CliError> {
        self.stop_active_session().await;
        let out = self.runner.run_json(["auth", "logout"]).await?;
        let status = out
            .json
            .as_ref()
            .and_then(|j| json_str(j, "status"))
            .unwrap_or_else(|| "logged_out".to_string());
        Ok(serde_json::json!({
            "status": status,
            "authenticated": false,
            "log_id": out.log_id,
            "stderr_warnings": out.stderr_warnings,
        }))
    }

    pub async fn stop_active_session(&self) {
        let previous = self.active_session.lock().await.take();
        if let Some(session) = previous {
            session.shutdown().await;
        }
    }

    fn spawn_poller(
        &self,
        state: Arc<EphemeralQrServerState>,
        cancel: CancellationToken,
        retry_after_seconds: f64,
        expires_at: Option<String>,
    ) -> JoinHandle<()> {
        let runner = self.runner.clone();
        let poll_lock = self.poll_lock.clone();
        let delay = Duration::from_secs_f64(retry_after_seconds.clamp(0.15, 15.0));
        let expiry_dt = expires_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => {}
                }

                if let Some(exp) = expiry_dt {
                    if Utc::now() >= exp {
                        let mut st = state.status.write().await;
                        st.status = "expired".to_string();
                        st.authenticated = false;
                        st.message = "二维码已过期，请重新调用 douyin_auth_login".to_string();
                        cancel.cancel();
                        break;
                    }
                }

                let poll_result = {
                    let _guard = poll_lock.lock().await;
                    runner.run_json(["auth", "login", "--complete"]).await
                };

                match poll_result {
                    Ok(out) => {
                        let json = out.json.unwrap_or(Value::Null);
                        let summary = parse_complete_status(&json, out.log_id, out.stderr_warnings);
                        if summary.authenticated {
                            {
                                let mut st = state.status.write().await;
                                st.status = "success".to_string();
                                st.authenticated = true;
                                st.message = "授权成功，页面即将关闭".to_string();
                                st.log_id = summary.log_id.clone();
                            }
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            cancel.cancel();
                            break;
                        } else if summary.status == "expired" || summary.status == "failed" {
                            {
                                let mut st = state.status.write().await;
                                st.status = summary.status.clone();
                                st.authenticated = false;
                                st.message = format!("授权结束: {}", summary.status);
                                st.log_id = summary.log_id.clone();
                            }
                            cancel.cancel();
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "background auth poll transient error");
                    }
                }
            }
        })
    }
}

async fn qr_page_handler(
    AxumPath(nonce): AxumPath<String>,
    State(state): State<Arc<EphemeralQrServerState>>,
) -> Response {
    if nonce != state.nonce {
        return StatusCode::NOT_FOUND.into_response();
    }
    let st = state.status.read().await;
    let expires = st.expires_at.as_deref().unwrap_or("");
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>Douyin CLI 扫码授权</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background: #0f172a; color: #f8fafc; display: flex; justify-content: center; align-items: center; min-height: 100vh; margin: 0; }}
  .card {{ background: #1e293b; border-radius: 16px; padding: 32px; max-width: 420px; text-align: center; box-shadow: 0 20px 50px rgba(0,0,0,0.4); }}
  img {{ width: 240px; height: 240px; background: #fff; padding: 12px; border-radius: 12px; margin: 16px 0; }}
  a {{ color: #38bdf8; }}
  .badge {{ display: inline-block; padding: 4px 12px; border-radius: 999px; background: #334155; font-size: 13px; }}
</style>
</head>
<body>
  <div class="card">
    <h2>抖音开放平台 CLI 授权</h2>
    <div id="status" class="badge">{status}</div>
    <div><img src="/login/{nonce}/qr.png" alt="Douyin Login QR"></div>
    <p id="countdown">过期时间: {expires}</p>
    <p><a href="{guide}" target="_blank" rel="noopener">查看官方《CLI使用说明》</a></p>
  </div>
<script>
const statusEl = document.getElementById('status');
setInterval(async () => {{
  try {{
    const res = await fetch('/login/{nonce}/status');
    if (!res.ok) return;
    const data = await res.json();
    statusEl.textContent = data.status + ' — ' + data.message;
  }} catch (_) {{}}
}}, 1500);
</script>
</body>
</html>"#,
        status = st.status,
        nonce = state.nonce,
        expires = expires,
        guide = OFFICIAL_CLI_GUIDE_URL
    );

    let mut resp = Html(html).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn qr_png_handler(
    AxumPath(nonce): AxumPath<String>,
    State(state): State<Arc<EphemeralQrServerState>>,
) -> Response {
    if nonce != state.nonce {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut resp = (StatusCode::OK, state.png_bytes.clone()).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn qr_status_handler(
    AxumPath(nonce): AxumPath<String>,
    State(state): State<Arc<EphemeralQrServerState>>,
) -> Response {
    if nonce != state.nonce {
        return StatusCode::NOT_FOUND.into_response();
    }
    let st = state.status.read().await.clone();
    let mut resp = Json(st).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn open_browser_best_effort(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

pub fn json_str(root: &Value, key: &str) -> Option<String> {
    root.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn json_bool(root: &Value, key: &str) -> Option<bool> {
    root.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(|v| v.as_bool())
}

fn json_f64(root: &Value, key: &str) -> Option<f64> {
    root.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(|v| v.as_f64())
}

fn parse_auth_status(
    json: &Value,
    log_id: Option<String>,
    stderr_warnings: Vec<String>,
) -> AuthStatusSummary {
    let status = json_str(json, "status").unwrap_or_else(|| "unknown".to_string());
    let authenticated = json_bool(json, "authenticated").unwrap_or_else(|| {
        matches!(
            status.to_ascii_lowercase().as_str(),
            "authenticated" | "success" | "logged_in" | "active"
        )
    });
    AuthStatusSummary {
        authenticated,
        status,
        account_name: json_str(json, "account_name")
            .or_else(|| json_str(json, "nickname"))
            .or_else(|| json_str(json, "user_name")),
        open_id: json_str(json, "open_id"),
        expires_at: json_str(json, "expires_at"),
        log_id: log_id.or_else(|| extract_log_id(json)),
        stderr_warnings,
    }
}

fn parse_complete_status(
    json: &Value,
    log_id: Option<String>,
    stderr_warnings: Vec<String>,
) -> AuthStatusSummary {
    let status = json_str(json, "status")
        .unwrap_or_else(|| "pending".to_string())
        .to_ascii_lowercase();
    let authenticated = matches!(status.as_str(), "success" | "authenticated");
    AuthStatusSummary {
        authenticated,
        status,
        account_name: json_str(json, "account_name").or_else(|| json_str(json, "nickname")),
        open_id: json_str(json, "open_id"),
        expires_at: json_str(json, "expires_at"),
        log_id: log_id.or_else(|| extract_log_id(json)),
        stderr_warnings,
    }
}
