use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use content_mcp_core::{redact_sensitive, CoreError, CoreResult};
use reqwest::Method;
use serde_json::{json, Map, Value};
use url::Url;

use crate::manifest::{AuthProbeConfig, HttpStepDef, RequestBodySpec};
use crate::template::{extract_json_value, TemplateContext};

/// Rendered HTTP request ready for dry-run inspection or L2 execution.
#[derive(Debug, Clone)]
pub struct RenderedHttpRequest {
    pub step_id: String,
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub content_type: Option<String>,
    pub body_bytes: Vec<u8>,
    pub in_page_fetch: bool,
}

impl RenderedHttpRequest {
    /// Produce a redacted summary safe for structured logs and diagnostics.
    pub fn redacted_summary(&self) -> String {
        let mut lines = vec![format!("{} {}", self.method, self.url)];
        for (k, v) in &self.headers {
            lines.push(format!("{k}: {v}"));
        }
        redact_sensitive(&lines.join("\n"))
    }
}

/// Optional transport for executing `in_page_fetch` steps inside a live browser page context.
#[async_trait]
pub trait InPageFetchBridge: Send + Sync {
    async fn fetch(&self, req: &RenderedHttpRequest) -> CoreResult<(u16, String)>;
}

/// Render an [`HttpStepDef`] against `base_url` and `ctx` without sending it.
pub fn render_http_step(
    base_url: &str,
    step: &HttpStepDef,
    ctx: &TemplateContext,
) -> CoreResult<RenderedHttpRequest> {
    let rendered_target = ctx.render_str(&step.url)?;
    let mut full_url =
        if rendered_target.starts_with("http://") || rendered_target.starts_with("https://") {
            Url::parse(&rendered_target).map_err(|e| {
                CoreError::InvalidArgument(format!("invalid step url '{rendered_target}': {e}"))
            })?
        } else {
            let base = Url::parse(base_url).map_err(|e| {
                CoreError::InvalidArgument(format!("invalid base_url '{base_url}': {e}"))
            })?;
            base.join(&rendered_target).map_err(|e| {
                CoreError::InvalidArgument(format!("failed to join url '{rendered_target}': {e}"))
            })?
        };

    if !step.query.is_empty() {
        let mut pairs = full_url.query_pairs_mut();
        for (k, v) in &step.query {
            pairs.append_pair(k, &ctx.render_str(v)?);
        }
    }

    let mut headers = BTreeMap::new();
    for (k, v) in &step.headers {
        let rendered_val = ctx.render_str(v)?;
        headers.insert(k.clone(), rendered_val);
    }

    let (content_type, body_bytes) = match &step.body {
        None | Some(RequestBodySpec::None) => (None, Vec::new()),
        Some(RequestBodySpec::Json { value }) => {
            let rendered = ctx.render_value(value)?;
            let bytes = serde_json::to_vec(&rendered).map_err(|e| {
                CoreError::InvalidArgument(format!("failed to serialize json body: {e}"))
            })?;
            (Some("application/json".to_string()), bytes)
        }
        Some(RequestBodySpec::Form { fields }) => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in fields {
                ser.append_pair(k, &ctx.render_str(v)?);
            }
            (
                Some("application/x-www-form-urlencoded".to_string()),
                ser.finish().into_bytes(),
            )
        }
        Some(RequestBodySpec::Multipart { fields }) => {
            let boundary = format!("----content-mcp-{}", uuid::Uuid::new_v4().simple());
            let mut buf = Vec::new();
            for field in fields {
                let val = ctx.render_str(&field.value)?;
                buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                if let Some(filename) = &field.filename {
                    let fname = ctx.render_str(filename)?;
                    buf.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
                            field.name, fname
                        )
                        .as_bytes(),
                    );
                } else {
                    buf.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{}\"\r\n",
                            field.name
                        )
                        .as_bytes(),
                    );
                }
                if let Some(ct) = &field.content_type {
                    buf.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
                }
                buf.extend_from_slice(b"\r\n");
                buf.extend_from_slice(val.as_bytes());
                buf.extend_from_slice(b"\r\n");
            }
            buf.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            (
                Some(format!("multipart/form-data; boundary={boundary}")),
                buf,
            )
        }
        Some(RequestBodySpec::Raw { content_type, body }) => {
            let rendered = ctx.render_str(body)?;
            (Some(content_type.clone()), rendered.into_bytes())
        }
    };

    Ok(RenderedHttpRequest {
        step_id: step.id.clone(),
        method: step.method.to_ascii_uppercase(),
        url: full_url.to_string(),
        headers,
        content_type,
        body_bytes,
        in_page_fetch: step.in_page_fetch,
    })
}

/// L2 network protocol executor supporting HTTP replay and optional in-page fetch bridge.
#[derive(Clone)]
pub struct L2ProtocolRunner {
    client: reqwest::Client,
    in_page_bridge: Option<std::sync::Arc<dyn InPageFetchBridge>>,
}

impl Default for L2ProtocolRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl L2ProtocolRunner {
    pub fn new() -> Self {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            in_page_bridge: None,
        }
    }

    pub fn with_in_page_bridge(mut self, bridge: std::sync::Arc<dyn InPageFetchBridge>) -> Self {
        self.in_page_bridge = Some(bridge);
        self
    }

    /// Execute a sequence of HTTP steps, updating `ctx.steps` with extracted values.
    pub async fn execute_steps(
        &self,
        base_url: &str,
        steps: &[HttpStepDef],
        ctx: &mut TemplateContext,
    ) -> CoreResult<Value> {
        if steps.is_empty() {
            return Err(CoreError::TierUnavailable(
                "no L2 protocol steps defined".into(),
            ));
        }

        let mut last_body = Value::Null;
        for step in steps {
            let rendered = render_http_step(base_url, step, ctx)?;
            tracing::debug!(
                step_id = %rendered.step_id,
                in_page = rendered.in_page_fetch,
                request = %rendered.redacted_summary(),
                "executing L2 declarative HTTP step"
            );

            let (status, body_text) = if rendered.in_page_fetch {
                if let Some(bridge) = &self.in_page_bridge {
                    bridge.fetch(&rendered).await?
                } else {
                    self.send_http(&rendered).await?
                }
            } else {
                self.send_http(&rendered).await?
            };

            let status_ok = if step.expected_statuses.is_empty() {
                (200..300).contains(&status)
            } else {
                step.expected_statuses.contains(&status)
            };

            if !status_ok {
                let safe_body = redact_sensitive(&body_text);
                if status == 401 || status == 403 {
                    return Err(CoreError::Unauthorized(format!(
                        "L2 step '{}' received HTTP {status}: {safe_body}",
                        step.id
                    )));
                }
                return Err(CoreError::TierUnavailable(format!(
                    "L2 step '{}' received unexpected HTTP {status}: {safe_body}",
                    step.id
                )));
            }

            let parsed_body =
                serde_json::from_str::<Value>(&body_text).unwrap_or(Value::String(body_text));

            let mut extracted = Map::new();
            extracted.insert("_status".into(), json!(status));
            for (name, selector) in &step.extract {
                if let Some(val) = extract_json_value(&parsed_body, selector) {
                    extracted.insert(name.clone(), val);
                }
            }
            ctx.set_step_outputs(&step.id, extracted);
            last_body = parsed_body;
        }

        Ok(last_body)
    }

    /// Execute an [`AuthProbeConfig`] and return whether the session is authenticated.
    pub async fn probe_auth(
        &self,
        base_url: &str,
        probe: &AuthProbeConfig,
        ctx: &TemplateContext,
    ) -> CoreResult<bool> {
        let step = HttpStepDef {
            id: "auth_probe".into(),
            method: probe.method.clone(),
            url: probe.url.clone(),
            query: BTreeMap::new(),
            headers: probe.headers.clone(),
            body: None,
            in_page_fetch: false,
            expected_statuses: vec![],
            extract: BTreeMap::new(),
        };
        let rendered = render_http_step(base_url, &step, ctx)?;
        let (status, body_text) = self.send_http(&rendered).await?;

        if probe
            .login_url_patterns
            .iter()
            .any(|p| !p.is_empty() && body_text.contains(p))
        {
            return Ok(false);
        }
        if status != probe.expected_status {
            return Ok(false);
        }
        if let (Some(pointer), Some(expected)) =
            (&probe.json_assert_pointer, &probe.json_assert_equals)
        {
            let Ok(json_body) = serde_json::from_str::<Value>(&body_text) else {
                return Ok(false);
            };
            let actual = extract_json_value(&json_body, pointer);
            return Ok(actual.as_ref() == Some(expected));
        }
        Ok(true)
    }

    async fn send_http(&self, req: &RenderedHttpRequest) -> CoreResult<(u16, String)> {
        let method = Method::from_bytes(req.method.as_bytes())
            .map_err(|e| CoreError::InvalidArgument(format!("invalid HTTP method: {e}")))?;
        let mut builder = self.client.request(method, &req.url);
        for (k, v) in &req.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        if let Some(ct) = &req.content_type {
            let has_ct = req
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("content-type"));
            if !has_ct {
                builder = builder.header("Content-Type", ct.as_str());
            }
        }
        if !req.body_bytes.is_empty() {
            builder = builder.body(req.body_bytes.clone());
        }

        let resp = builder.send().await.map_err(|e| {
            let safe = redact_sensitive(&e.to_string());
            if e.is_timeout() {
                CoreError::Timeout(format!("L2 HTTP request timed out: {safe}"))
            } else {
                CoreError::TierUnavailable(format!("L2 HTTP request failed: {safe}"))
            }
        })?;

        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| CoreError::TierUnavailable(format!("failed reading HTTP body: {e}")))?;
        Ok((status, text))
    }
}
