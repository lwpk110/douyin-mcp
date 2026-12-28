use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use content_mcp_core::{CoreError, CoreResult};
use content_mcp_declarative::SessionHeaderBinding;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use uuid::Uuid;

/// Static asset extensions automatically ignored by [`NetworkRecorder`].
const STATIC_EXTENSIONS: &[&str] = &[
    ".js", ".mjs", ".cjs", ".css", ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".ico",
    ".woff", ".woff2", ".ttf", ".eot", ".otf", ".map", ".mp4", ".webm", ".avi", ".mov", ".avif",
    ".mp3", ".wav", ".wasm",
];

/// Sensitive HTTP header names stripped and mapped to `SessionHeaderBinding`.
const SENSITIVE_HEADERS: &[&str] = &[
    "cookie",
    "set-cookie",
    "authorization",
    "proxy-authorization",
    "x-csrf-token",
    "x-xsrf-token",
    "x-api-key",
    "x-auth-token",
    "x-session-token",
];

/// One recorded HTTP request (with sensitive header values stripped).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedRequest {
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub resource_type: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub required_session_headers: Vec<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    pub timestamp: DateTime<Utc>,
}

/// One recorded HTTP response sample.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedResponse {
    pub status: u16,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
}

/// Paired request/response exchange captured during a recording session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedExchange {
    pub request: RecordedRequest,
    #[serde(default)]
    pub response: Option<RecordedResponse>,
}

/// Snapshot of a recording session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecorderSession {
    pub session_id: String,
    pub target_url: String,
    pub started_at: DateTime<Utc>,
    pub stopped_at: Option<DateTime<Utc>>,
    pub exchanges: Vec<RecordedExchange>,
    pub session_headers: Vec<SessionHeaderBinding>,
    /// Fingerprints (exact values) of stripped secrets held ONLY in memory for leak detection.
    #[serde(skip)]
    pub captured_secret_values: BTreeSet<String>,
}

/// In-memory network recorder supporting CDP event ingestion, programmatic injection,
/// and HAR 1.2 import while stripping sensitive credentials and static assets.
#[derive(Debug, Clone)]
pub struct NetworkRecorder {
    session: RecorderSession,
    pending_requests: BTreeMap<String, usize>,
    seen_session_headers: BTreeSet<String>,
}

impl NetworkRecorder {
    pub fn start(target_url: impl Into<String>) -> Self {
        Self::start_with_id(Uuid::new_v4().to_string(), target_url)
    }

    pub fn start_with_id(session_id: impl Into<String>, target_url: impl Into<String>) -> Self {
        Self {
            session: RecorderSession {
                session_id: session_id.into(),
                target_url: target_url.into(),
                started_at: Utc::now(),
                stopped_at: None,
                exchanges: Vec::new(),
                session_headers: Vec::new(),
                captured_secret_values: BTreeSet::new(),
            },
            pending_requests: BTreeMap::new(),
            seen_session_headers: BTreeSet::new(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    pub fn exchange_count(&self) -> usize {
        self.session.exchanges.len()
    }

    /// Finish recording and return the finalized [`RecorderSession`].
    pub fn stop(mut self) -> RecorderSession {
        self.session.stopped_at = Some(Utc::now());
        self.session
    }

    /// Snapshot current session state without stopping recording.
    pub fn snapshot(&self) -> RecorderSession {
        self.session.clone()
    }

    /// Record a request/response pair directly (useful for unit tests and offline pipelines).
    /// Returns `true` if kept, `false` if filtered out as a static asset.
    #[allow(clippy::too_many_arguments)]
    pub fn record_exchange(
        &mut self,
        method: &str,
        url: &str,
        resource_type: &str,
        req_headers: BTreeMap<String, String>,
        req_body: Option<String>,
        resp_status: Option<u16>,
        resp_mime: Option<&str>,
        resp_headers: BTreeMap<String, String>,
        resp_body: Option<String>,
    ) -> bool {
        if is_static_asset(url, resource_type, resp_mime.unwrap_or("")) {
            return false;
        }
        let req_id = Uuid::new_v4().to_string();
        let (safe_req_headers, required_session_headers) = self.sanitize_headers(&req_headers);
        let content_type = find_header_ci(&req_headers, "content-type");

        let response = resp_status.map(|status| {
            let (safe_resp_headers, _) = self.sanitize_headers(&resp_headers);
            RecordedResponse {
                status,
                mime_type: resp_mime.unwrap_or("").to_string(),
                headers: safe_resp_headers,
                body: resp_body,
            }
        });

        let exchange = RecordedExchange {
            request: RecordedRequest {
                request_id: req_id,
                method: method.to_ascii_uppercase(),
                url: url.to_string(),
                resource_type: resource_type.to_string(),
                headers: safe_req_headers,
                required_session_headers,
                content_type,
                body: req_body,
                timestamp: Utc::now(),
            },
            response,
        };
        self.session.exchanges.push(exchange);
        true
    }

    /// Ingest a raw CDP event JSON message (`Network.requestWillBeSent` or `Network.responseReceived`).
    /// Returns `true` if the event was recorded/updated.
    pub fn ingest_cdp_event(&mut self, event: &Value) -> bool {
        let method = event
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = event.get("params").unwrap_or(&Value::Null);

        match method {
            "Network.requestWillBeSent" => {
                let req_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let resource_type = params.get("type").and_then(Value::as_str).unwrap_or("XHR");
                let Some(req_obj) = params.get("request") else {
                    return false;
                };
                let url = req_obj
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let http_method = req_obj
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("GET");

                if is_static_asset(url, resource_type, "") {
                    return false;
                }

                let raw_headers = json_obj_to_headers(req_obj.get("headers"));
                let (safe_headers, required_session_headers) = self.sanitize_headers(&raw_headers);
                let content_type = find_header_ci(&raw_headers, "content-type");
                let body = req_obj
                    .get("postData")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                let idx = self.session.exchanges.len();
                self.session.exchanges.push(RecordedExchange {
                    request: RecordedRequest {
                        request_id: req_id.clone(),
                        method: http_method.to_ascii_uppercase(),
                        url: url.to_string(),
                        resource_type: resource_type.to_string(),
                        headers: safe_headers,
                        required_session_headers,
                        content_type,
                        body,
                        timestamp: Utc::now(),
                    },
                    response: None,
                });
                if !req_id.is_empty() {
                    self.pending_requests.insert(req_id, idx);
                }
                true
            }
            "Network.responseReceived" => {
                let req_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(&idx) = self.pending_requests.get(req_id) else {
                    return false;
                };
                let Some(resp_obj) = params.get("response") else {
                    return false;
                };
                let status = resp_obj.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let mime_type = resp_obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let raw_headers = json_obj_to_headers(resp_obj.get("headers"));
                let (safe_headers, _) = self.sanitize_headers(&raw_headers);
                let body = params
                    .get("body")
                    .or_else(|| resp_obj.get("body"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                if let Some(ex) = self.session.exchanges.get_mut(idx) {
                    ex.response = Some(RecordedResponse {
                        status,
                        mime_type,
                        headers: safe_headers,
                        body,
                    });
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Import entries from a HAR 1.2 JSON document. Returns the number of kept exchanges.
    pub fn import_har(&mut self, har_json: &str) -> CoreResult<usize> {
        let root: Value = serde_json::from_str(har_json)
            .map_err(|e| CoreError::InvalidArgument(format!("invalid HAR JSON: {e}")))?;
        let entries = root
            .pointer("/log/entries")
            .and_then(Value::as_array)
            .ok_or_else(|| CoreError::InvalidArgument("HAR missing log.entries array".into()))?;

        let mut kept = 0usize;
        for entry in entries {
            let Some(req) = entry.get("request") else {
                continue;
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("GET");
            let url = req.get("url").and_then(Value::as_str).unwrap_or("");
            let req_headers = har_headers_to_map(req.get("headers"));
            let req_body = req
                .pointer("/postData/text")
                .and_then(Value::as_str)
                .map(ToString::to_string);

            let resp = entry.get("response");
            let resp_status = resp
                .and_then(|r| r.get("status"))
                .and_then(Value::as_u64)
                .map(|s| s as u16);
            let resp_mime = resp
                .and_then(|r| r.pointer("/content/mimeType"))
                .and_then(Value::as_str);
            let resp_headers = har_headers_to_map(resp.and_then(|r| r.get("headers")));
            let resp_body = resp
                .and_then(|r| r.pointer("/content/text"))
                .and_then(Value::as_str)
                .map(ToString::to_string);

            if self.record_exchange(
                method,
                url,
                "XHR",
                req_headers,
                req_body,
                resp_status,
                resp_mime,
                resp_headers,
                resp_body,
            ) {
                kept += 1;
            }
        }
        Ok(kept)
    }

    fn sanitize_headers(
        &mut self,
        raw: &BTreeMap<String, String>,
    ) -> (BTreeMap<String, String>, Vec<String>) {
        let mut safe = BTreeMap::new();
        let mut required = Vec::new();
        for (k, v) in raw {
            let lower = k.to_ascii_lowercase();
            if is_sensitive_header(&lower) {
                let trimmed = v.trim();
                if !trimmed.is_empty() && trimmed.len() >= 6 {
                    self.session
                        .captured_secret_values
                        .insert(trimmed.to_string());
                }
                if !lower.eq_ignore_ascii_case("set-cookie") {
                    required.push(lower.clone());
                    if self.seen_session_headers.insert(lower.clone()) {
                        self.session.session_headers.push(SessionHeaderBinding {
                            name: lower.clone(),
                            header_name: k.clone(),
                            required: true,
                            description: format!("Captured session header '{k}' (stripped)"),
                        });
                    }
                }
            } else {
                safe.insert(k.clone(), v.clone());
            }
        }
        (safe, required)
    }
}

pub fn is_sensitive_header(lower_name: &str) -> bool {
    SENSITIVE_HEADERS.contains(&lower_name)
}

pub fn is_static_asset(url: &str, resource_type: &str, mime_type: &str) -> bool {
    let rt = resource_type.to_ascii_lowercase();
    if matches!(
        rt.as_str(),
        "image" | "stylesheet" | "script" | "font" | "media" | "manifest" | "ping"
    ) {
        return true;
    }

    let mt = mime_type.to_ascii_lowercase();
    if mt.starts_with("image/")
        || mt.starts_with("font/")
        || mt.starts_with("video/")
        || mt.starts_with("audio/")
        || mt.contains("text/css")
        || mt.contains("javascript")
    {
        return true;
    }

    let path = Url::parse(url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|_| url.split('?').next().unwrap_or(url).to_ascii_lowercase());
    STATIC_EXTENSIONS.iter().any(|ext| path.ends_with(ext))
}

fn find_header_ci(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

fn json_obj_to_headers(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            map.insert(k.clone(), s);
        }
    }
    map
}

fn har_headers_to_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(arr) = val.and_then(Value::as_array) {
        for item in arr {
            if let (Some(name), Some(value)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                map.insert(name.to_string(), value.to_string());
            }
        }
    }
    map
}
