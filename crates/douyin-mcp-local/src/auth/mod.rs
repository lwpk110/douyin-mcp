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

use crate::cli::{extract_log_id, CliCommandOutput, CliError, CliRunner};

const STATUS_BUSINESS_STATUSES: &[&str] = &[
    "valid",
    "expired",
    "credentials_missing",
    "logged_in",
    "logged_out",
    "authenticated",
    "active",
    "pending",
    "success",
];
const LOGIN_BUSINESS_STATUSES: &[&str] = &["success", "authenticated", "pending"];
const COMPLETE_BUSINESS_STATUSES: &[&str] = &[
    "pending",
    "success",
    "authenticated",
    "logged_in",
    "active",
    "valid",
    "expired",
    "failed",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthStatusSummary {
    pub authenticated: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reauthorization_required: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_scopes_count: Option<usize>,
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
        ensure_auth_cli_ok(&out, STATUS_BUSINESS_STATUSES)?;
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
        ensure_auth_cli_ok(&out, LOGIN_BUSINESS_STATUSES)?;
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
                .or_else(|| json.pointer("/error/message").and_then(non_empty_str))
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
            ensure_auth_cli_ok(&out, COMPLETE_BUSINESS_STATUSES)?;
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
        ensure_auth_cli_ok(&out, &[])?;
        let json = out.json.unwrap_or(Value::Null);
        let status = json_str(&json, "status").unwrap_or_else(|| "logged_out".to_string());
        Ok(serde_json::json!({
            "status": status,
            "authenticated": false,
            "log_id": out.log_id.or_else(|| extract_log_id(&json)),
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
                    Ok(out) => match ensure_auth_cli_ok(&out, COMPLETE_BUSINESS_STATUSES) {
                        Ok(()) => {
                            let json = out.json.unwrap_or(Value::Null);
                            let summary =
                                parse_complete_status(&json, out.log_id, out.stderr_warnings);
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
                        Err(CliError::NonZeroExit {
                            message, log_id, ..
                        }) => {
                            if is_retryable_cli_error(out.json.as_ref()) {
                                tracing::debug!(
                                    error = %message,
                                    "background auth poll retryable error"
                                );
                                continue;
                            }
                            fail_ephemeral_status(
                                &state,
                                &cancel,
                                format!("授权失败: {message}"),
                                log_id,
                            )
                            .await;
                            break;
                        }
                        Err(err) => {
                            fail_ephemeral_status(
                                &state,
                                &cancel,
                                format!("授权失败: {err}"),
                                None,
                            )
                            .await;
                            break;
                        }
                    },
                    Err(CliError::Timeout { .. }) => {
                        tracing::debug!("background auth poll transient timeout");
                    }
                    Err(CliError::NonZeroExit {
                        message, log_id, ..
                    }) => {
                        fail_ephemeral_status(
                            &state,
                            &cancel,
                            format!("授权失败: {message}"),
                            log_id,
                        )
                        .await;
                        break;
                    }
                    Err(err) => {
                        fail_ephemeral_status(&state, &cancel, format!("授权失败: {err}"), None)
                            .await;
                        break;
                    }
                }
            }
        })
    }
}

async fn fail_ephemeral_status(
    state: &EphemeralQrServerState,
    cancel: &CancellationToken,
    message: String,
    log_id: Option<String>,
) {
    {
        let mut st = state.status.write().await;
        st.status = "failed".to_string();
        st.authenticated = false;
        st.message = message;
        st.log_id = log_id;
    }
    cancel.cancel();
}

fn value_to_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn non_empty_str(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_nonzero_err_no(json: &Value) -> Option<i64> {
    ["/data/err_no", "/err_no"]
        .into_iter()
        .find_map(|ptr| json.pointer(ptr).and_then(value_to_i64).filter(|n| *n != 0))
}

fn has_error_field(json: &Value) -> bool {
    match json.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

fn has_valid_business_status(json: &Value, valid_statuses: &[&str]) -> bool {
    let candidate = non_empty_json_str(json, "credential_status")
        .or_else(|| non_empty_json_str(json, "status"));
    candidate.is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        valid_statuses.iter().any(|allowed| *allowed == lower)
    })
}

fn is_retryable_cli_error(json: Option<&Value>) -> bool {
    json.and_then(|j| j.pointer("/error/retryable"))
        .and_then(|v| v.as_bool())
        == Some(true)
}

fn ensure_auth_cli_ok(
    out: &CliCommandOutput,
    valid_nonzero_statuses: &[&str],
) -> Result<(), CliError> {
    let json = out.json.as_ref().unwrap_or(&Value::Null);
    let log_id = out.log_id.clone().or_else(|| extract_log_id(json));
    let exit_code = if out.exit_code != 0 { out.exit_code } else { 1 };

    let ok_false = json.get("ok").and_then(|v| v.as_bool()) == Some(false);
    let err_no = extract_nonzero_err_no(json);
    let error_code = json.pointer("/error/code").and_then(non_empty_str);
    let error_message = json.pointer("/error/message").and_then(non_empty_str);
    let has_error = error_code.is_some() || error_message.is_some() || has_error_field(json);
    let missing_valid_status =
        out.exit_code != 0 && !has_valid_business_status(json, valid_nonzero_statuses);

    if !ok_false && err_no.is_none() && !has_error && !missing_valid_status {
        return Ok(());
    }

    let msg = error_message.or_else(|| {
        ["/data/err_msg", "/err_msg", "/message", "/error"]
            .into_iter()
            .find_map(|ptr| json.pointer(ptr).and_then(non_empty_str))
    });

    let mut prefixes = Vec::new();
    if let Some(code) = error_code {
        prefixes.push(code);
    }
    if let Some(n) = err_no {
        prefixes.push(format!("err_no={n}"));
    }

    let message = match (prefixes.is_empty(), msg) {
        (false, Some(m)) => format!("{}: {m}", prefixes.join(", ")),
        (false, None) => prefixes.join(", "),
        (true, Some(m)) => m,
        (true, None) if ok_false => "CLI returned ok=false".to_string(),
        (true, None) if has_error => "CLI returned an error".to_string(),
        (true, None) => format!("CLI exited with code {}", out.exit_code),
    };

    Err(CliError::NonZeroExit {
        exit_code,
        message,
        log_id,
    })
}

fn html_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

async fn qr_page_handler(
    AxumPath(nonce): AxumPath<String>,
    State(state): State<Arc<EphemeralQrServerState>>,
) -> Response {
    if nonce != state.nonce {
        return StatusCode::NOT_FOUND.into_response();
    }
    let st = state.status.read().await;
    let status = html_escape(&st.status);
    let expires = html_escape(st.expires_at.as_deref().unwrap_or(""));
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
        status = status,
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

fn non_empty_json_str(root: &Value, key: &str) -> Option<String> {
    json_str(root, key).filter(|s| !s.trim().is_empty())
}

fn json_str_vec(root: &Value, key: &str) -> Vec<String> {
    root.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn json_array_len(root: &Value, key: &str) -> Option<usize> {
    root.get("data")
        .and_then(|d| d.get(key))
        .or_else(|| root.get(key))
        .and_then(|v| v.as_array())
        .map(Vec::len)
}

fn parse_auth_status(
    json: &Value,
    log_id: Option<String>,
    stderr_warnings: Vec<String>,
) -> AuthStatusSummary {
    let credential_status = non_empty_json_str(json, "credential_status");
    let logged_in = json_bool(json, "logged_in");
    let status = credential_status
        .clone()
        .or_else(|| non_empty_json_str(json, "status"))
        .unwrap_or_else(|| {
            if logged_in == Some(true) {
                "logged_in".to_string()
            } else {
                "unknown".to_string()
            }
        });
    let authenticated = logged_in
        .or_else(|| json_bool(json, "authenticated"))
        .unwrap_or_else(|| {
            matches!(
                status.to_ascii_lowercase().as_str(),
                "authenticated" | "success" | "logged_in" | "active" | "valid"
            )
        });

    AuthStatusSummary {
        authenticated,
        status,
        credential_status,
        reauthorization_required: json_bool(json, "reauthorization_required"),
        missing_scopes: json_str_vec(json, "missing_scopes"),
        requested_scopes_count: json_array_len(json, "requested_scopes"),
        account_name: non_empty_json_str(json, "account_name")
            .or_else(|| non_empty_json_str(json, "nickname"))
            .or_else(|| non_empty_json_str(json, "user_name")),
        open_id: non_empty_json_str(json, "open_id"),
        expires_at: non_empty_json_str(json, "expires_at"),
        log_id: log_id.or_else(|| extract_log_id(json)),
        stderr_warnings,
    }
}

fn parse_complete_status(
    json: &Value,
    log_id: Option<String>,
    stderr_warnings: Vec<String>,
) -> AuthStatusSummary {
    let credential_status = non_empty_json_str(json, "credential_status");
    let logged_in = json_bool(json, "logged_in");
    let status = non_empty_json_str(json, "status")
        .or_else(|| credential_status.clone())
        .unwrap_or_else(|| {
            if logged_in == Some(true) {
                "success".to_string()
            } else {
                "pending".to_string()
            }
        })
        .to_ascii_lowercase();
    let authenticated = logged_in
        .or_else(|| json_bool(json, "authenticated"))
        .unwrap_or(matches!(
            status.as_str(),
            "success" | "authenticated" | "logged_in" | "active" | "valid"
        ));

    AuthStatusSummary {
        authenticated,
        status,
        credential_status,
        reauthorization_required: json_bool(json, "reauthorization_required"),
        missing_scopes: json_str_vec(json, "missing_scopes"),
        requested_scopes_count: json_array_len(json, "requested_scopes"),
        account_name: non_empty_json_str(json, "account_name")
            .or_else(|| non_empty_json_str(json, "nickname"))
            .or_else(|| non_empty_json_str(json, "user_name")),
        open_id: non_empty_json_str(json, "open_id"),
        expires_at: non_empty_json_str(json, "expires_at"),
        log_id: log_id.or_else(|| extract_log_id(json)),
        stderr_warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_auth_status_live_1_0_12_payload_and_strips_secrets() {
        let payload = serde_json::json!({
            "ok": true,
            "data": {
                "credential_status": "valid",
                "expires_at": "2026-12-05T11:19:06.4420399+08:00",
                "logged_in": true,
                "missing_scopes": [],
                "open_id": "_000_open_id_demo",
                "reauthorization_reason": "",
                "reauthorization_required": false,
                "requested_scopes": ["user_info", "video.list.bind", "video.data.bind"],
                "required_scopes": ["user_info", "video.list.bind", "video.data.bind"],
                "scope_verification": "verified",
                "access_token": "secret_access_token_should_never_leak",
                "refresh_token": "secret_refresh_token_should_never_leak",
                "client_secret": "secret_client_should_never_leak"
            },
            "meta": { "schema_version": "1" }
        });

        let summary = parse_auth_status(&payload, None, Vec::new());
        assert!(summary.authenticated);
        assert_eq!(summary.status, "valid");
        assert_eq!(summary.credential_status.as_deref(), Some("valid"));
        assert_eq!(summary.reauthorization_required, Some(false));
        assert!(summary.missing_scopes.is_empty());
        assert_eq!(summary.requested_scopes_count, Some(3));
        assert_eq!(summary.open_id.as_deref(), Some("_000_open_id_demo"));
        assert_eq!(
            summary.expires_at.as_deref(),
            Some("2026-12-05T11:19:06.4420399+08:00")
        );

        let serialized = serde_json::to_value(&summary).unwrap();
        let serialized_text = serde_json::to_string(&summary).unwrap();
        assert!(!serialized_text.contains("access_token"));
        assert!(!serialized_text.contains("refresh_token"));
        assert!(!serialized_text.contains("client_secret"));
        assert!(!serialized_text.contains("secret_"));
        assert!(!serialized_text.contains("reauthorization_reason"));
        assert!(serialized.get("missing_scopes").is_none());
        assert_eq!(
            serialized
                .get("requested_scopes_count")
                .and_then(|v| v.as_u64()),
            Some(3)
        );
    }

    #[test]
    fn parse_auth_status_logged_out_expired_and_missing_scopes() {
        let expired = serde_json::json!({
            "ok": true,
            "data": {
                "credential_status": "expired",
                "logged_in": false,
                "missing_scopes": ["video.list.bind", "video.data.bind"],
                "reauthorization_required": true,
                "requested_scopes": ["user_info"],
                "open_id": ""
            }
        });
        let summary = parse_auth_status(&expired, None, Vec::new());
        assert!(!summary.authenticated);
        assert_eq!(summary.status, "expired");
        assert_eq!(summary.credential_status.as_deref(), Some("expired"));
        assert_eq!(summary.reauthorization_required, Some(true));
        assert_eq!(
            summary.missing_scopes,
            vec!["video.list.bind".to_string(), "video.data.bind".to_string()]
        );
        assert_eq!(summary.requested_scopes_count, Some(1));
        assert_eq!(summary.open_id, None);

        let logged_in_only = serde_json::json!({ "ok": true, "data": { "logged_in": true } });
        let summary_in = parse_auth_status(&logged_in_only, None, Vec::new());
        assert!(summary_in.authenticated);
        assert_eq!(summary_in.status, "logged_in");

        let logged_out_only = serde_json::json!({ "ok": true, "data": { "logged_in": false } });
        let summary_out = parse_auth_status(&logged_out_only, None, Vec::new());
        assert!(!summary_out.authenticated);
        assert_eq!(summary_out.status, "unknown");

        let cred_valid_only =
            serde_json::json!({ "ok": true, "data": { "credential_status": "valid" } });
        let summary_valid = parse_auth_status(&cred_valid_only, None, Vec::new());
        assert!(summary_valid.authenticated);
        assert_eq!(summary_valid.status, "valid");
    }

    #[test]
    fn parse_auth_status_and_complete_legacy_mock_compatibility() {
        let legacy_authed = serde_json::json!({
            "err_no": 0,
            "log_id": "mock_log_auth_status_001",
            "data": {
                "status": "authenticated",
                "authenticated": true,
                "account_name": "DouyinDemoCreator",
                "open_id": "open_demo_8801",
                "expires_at": "2027-01-01T00:00:00Z",
                "access_token": "mock_secret_access_token_never_leak"
            }
        });
        let summary_authed = parse_auth_status(&legacy_authed, None, Vec::new());
        assert!(summary_authed.authenticated);
        assert_eq!(summary_authed.status, "authenticated");
        assert_eq!(summary_authed.credential_status, None);
        assert_eq!(summary_authed.reauthorization_required, None);
        assert!(summary_authed.missing_scopes.is_empty());
        assert_eq!(summary_authed.requested_scopes_count, None);
        assert_eq!(
            summary_authed.account_name.as_deref(),
            Some("DouyinDemoCreator")
        );
        assert_eq!(
            summary_authed.log_id.as_deref(),
            Some("mock_log_auth_status_001")
        );
        let serialized = serde_json::to_value(&summary_authed).unwrap();
        assert!(serialized.get("credential_status").is_none());
        assert!(serialized.get("reauthorization_required").is_none());
        assert!(serialized.get("missing_scopes").is_none());
        assert!(serialized.get("requested_scopes_count").is_none());

        let legacy_logged_out = serde_json::json!({
            "err_no": 0,
            "data": {
                "status": "logged_out",
                "authenticated": false
            }
        });
        let summary_out = parse_auth_status(&legacy_logged_out, None, Vec::new());
        assert!(!summary_out.authenticated);
        assert_eq!(summary_out.status, "logged_out");

        let complete_pending = serde_json::json!({
            "err_no": 0,
            "data": { "status": "pending" }
        });
        let pending = parse_complete_status(&complete_pending, None, Vec::new());
        assert!(!pending.authenticated);
        assert_eq!(pending.status, "pending");

        let complete_success = serde_json::json!({
            "err_no": 0,
            "data": { "status": "success", "open_id": "open_demo_8801" }
        });
        let success = parse_complete_status(&complete_success, None, Vec::new());
        assert!(success.authenticated);
        assert_eq!(success.status, "success");

        let complete_v1_0_12 = serde_json::json!({
            "ok": true,
            "data": {
                "logged_in": true,
                "credential_status": "valid",
                "reauthorization_required": false,
                "missing_scopes": [],
                "requested_scopes": ["user_info"]
            }
        });
        let completed_live = parse_complete_status(&complete_v1_0_12, None, Vec::new());
        assert!(completed_live.authenticated);
        assert_eq!(completed_live.status, "valid");
        assert_eq!(completed_live.credential_status.as_deref(), Some("valid"));
        assert_eq!(completed_live.requested_scopes_count, Some(1));
    }

    fn write_json_exit_script(
        dir: &std::path::Path,
        name: &str,
        payload: &str,
        exit_code: i32,
    ) -> PathBuf {
        let payload_path = dir.join(format!("{name}.json"));
        std::fs::write(&payload_path, payload.as_bytes()).unwrap();

        #[cfg(windows)]
        {
            let script = dir.join(format!("{name}.cmd"));
            let content = format!(
                "@echo off\r\ntype \"{}\"\r\nexit /b {exit_code}\r\n",
                payload_path.display()
            );
            std::fs::write(&script, content).unwrap();
            script
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join(format!("{name}.sh"));
            let content = format!(
                "#!/bin/sh\ncat \"{}\"\nexit {exit_code}\n",
                payload_path.display()
            );
            std::fs::write(&script, content).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        }
    }

    #[tokio::test]
    async fn auth_methods_surface_live_1_0_12_ok_false_and_nonzero_errors() {
        let dir = tempfile::tempdir().unwrap();
        let error_payload = r#"{"ok":false,"data":{"err_no":28001050,"err_msg":"auth endpoint failed","log_id":"log_auth_err_1"},"error":{"code":"AUTH_FAILED","message":"auth endpoint failed","retryable":false,"http_status":401,"log_id":"log_auth_err_1"},"meta":{"schema_version":"1"}}"#;
        let script = write_json_exit_script(dir.path(), "auth_err", error_payload, 1);
        let runner = Arc::new(
            CliRunner::new(
                script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let manager = AuthManager::new(runner, true);

        for res in [
            manager.status().await.map(|_| ()),
            manager.login().await.map(|_| ()),
            manager.complete().await.map(|_| ()),
            manager.logout().await.map(|_| ()),
        ] {
            match res.unwrap_err() {
                CliError::NonZeroExit {
                    exit_code,
                    message,
                    log_id,
                } => {
                    assert_eq!(exit_code, 1);
                    assert!(message.contains("AUTH_FAILED"));
                    assert!(message.contains("auth endpoint failed"));
                    assert_eq!(log_id.as_deref(), Some("log_auth_err_1"));
                }
                other => panic!("expected NonZeroExit, got {other:?}"),
            }
        }

        // Non-zero exit without a valid business status (even without ok=false) must fail too.
        let invalid_status_payload = r#"{"data":{"status":"corrupt_state"}}"#;
        let script2 =
            write_json_exit_script(dir.path(), "invalid_status", invalid_status_payload, 1);
        let runner2 = Arc::new(
            CliRunner::new(
                script2,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let manager2 = AuthManager::new(runner2, true);
        assert!(matches!(
            manager2.status().await.unwrap_err(),
            CliError::NonZeroExit { exit_code: 1, .. }
        ));
    }

    #[tokio::test]
    async fn spawn_poller_stops_cleanly_and_records_error_on_fatal_ok_false() {
        let dir = tempfile::tempdir().unwrap();
        let error_payload = r#"{"ok":false,"error":{"code":"SESSION_INVALID","message":"qr session expired on server","retryable":false,"log_id":"log_poll_fatal_1"}}"#;
        let script = write_json_exit_script(dir.path(), "poll_fatal", error_payload, 1);
        let runner = Arc::new(
            CliRunner::new(
                script,
                "test",
                None,
                dir.path(),
                Duration::from_millis(5000),
            )
            .unwrap(),
        );
        let manager = AuthManager::new(runner, true);

        let state = Arc::new(EphemeralQrServerState {
            nonce: "testnonce".to_string(),
            png_bytes: Vec::new(),
            status: RwLock::new(EphemeralStatusPayload {
                status: "pending".to_string(),
                authenticated: false,
                expires_at: None,
                message: "waiting".to_string(),
                log_id: None,
            }),
        });
        let cancel = CancellationToken::new();
        let handle = manager.spawn_poller(state.clone(), cancel.clone(), 0.15, None);

        tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("poller should terminate promptly on fatal error")
            .unwrap();
        assert!(cancel.is_cancelled());

        let st = state.status.read().await;
        assert_eq!(st.status, "failed");
        assert!(!st.authenticated);
        assert!(st.message.contains("SESSION_INVALID"));
        assert!(st.message.contains("qr session expired on server"));
        assert_eq!(st.log_id.as_deref(), Some("log_poll_fatal_1"));
    }

    #[tokio::test]
    async fn qr_page_handler_escapes_html_in_status_and_expires_at() {
        assert_eq!(
            html_escape(r#"<script>alert("x&'y")</script>"#),
            "&lt;script&gt;alert(&quot;x&amp;&#x27;y&quot;)&lt;/script&gt;"
        );

        let state = Arc::new(EphemeralQrServerState {
            nonce: "nonce123".to_string(),
            png_bytes: Vec::new(),
            status: RwLock::new(EphemeralStatusPayload {
                status: r#"<script>bad"&'</script>"#.to_string(),
                authenticated: false,
                expires_at: Some(r#"<img src=x onerror="alert(1)">"#.to_string()),
                message: "ok".to_string(),
                log_id: None,
            }),
        });

        let resp = qr_page_handler(AxumPath("nonce123".to_string()), State(state)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!body.contains("<script>bad"));
        assert!(!body.contains("<img src=x"));
        assert!(body.contains("&lt;script&gt;bad&quot;&amp;&#x27;&lt;/script&gt;"));
        assert!(body.contains("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;"));
    }
}
