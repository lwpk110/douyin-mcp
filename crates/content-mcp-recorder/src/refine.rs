use std::collections::BTreeMap;

use content_mcp_core::ContentKind;
use content_mcp_declarative::{
    ActionDef, AuthProbeConfig, CustomToolDef, DeclarativeActions, DeclarativePluginManifest,
    DomStepDef, HttpStepDef, RequestBodySpec,
};
use serde_json::{json, Map, Value};
use url::Url;

use crate::record::{RecordedExchange, RecorderSession};

/// Options controlling how a [`RecorderSession`] is refined into a declarative plugin manifest.
#[derive(Debug, Clone)]
pub struct RefineOptions {
    pub plugin_id: String,
    pub display_name: String,
    pub version: String,
    pub supported_content_kinds: Vec<ContentKind>,
    pub custom_tool_name: Option<String>,
}

impl RefineOptions {
    pub fn new(plugin_id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            display_name: display_name.into(),
            version: "0.1.0".to_string(),
            supported_content_kinds: vec![ContentKind::Article],
            custom_tool_name: None,
        }
    }
}

/// Converts a recorded Web session into an editable declarative YAML/JSON plugin manifest.
pub struct Refiner;

impl Refiner {
    pub fn refine(session: &RecorderSession, opts: RefineOptions) -> DeclarativePluginManifest {
        let base_url = infer_base_url(session);

        let auth_probe = infer_auth_probe(session, &base_url);
        let publish_exchange = pick_publish_exchange(session);

        let (publish_action, custom_tools) = if let Some(ex) = publish_exchange {
            let (step, input_schema, output_mapping) =
                build_step_and_schema(ex, &base_url, "publish");
            let dom_fallback = default_dom_fallback(&base_url);
            let action = ActionDef {
                description: format!(
                    "Refined publish action from {} {}",
                    ex.request.method,
                    path_of(&ex.request.url)
                ),
                steps: vec![step.clone()],
                dom_fallback: dom_fallback.clone(),
                output_mapping: output_mapping.clone(),
            };
            let tool_name = opts
                .custom_tool_name
                .clone()
                .unwrap_or_else(|| format!("{}__publish", opts.plugin_id.replace('-', "_")));
            let custom_tool = CustomToolDef {
                name: tool_name,
                description: format!(
                    "Auto-refined Web-to-MCP tool for {} ({} {})",
                    opts.display_name,
                    ex.request.method,
                    path_of(&ex.request.url)
                ),
                input_schema,
                read_only: false,
                steps: vec![step],
                dom_fallback,
                output_mapping,
            };
            (Some(action), vec![custom_tool])
        } else {
            (None, Vec::new())
        };

        DeclarativePluginManifest {
            id: opts.plugin_id,
            display_name: opts.display_name,
            version: opts.version,
            base_url,
            supported_content_kinds: opts.supported_content_kinds,
            supports_draft: false,
            supports_schedule: false,
            auth_probe,
            session_headers: session.session_headers.clone(),
            actions: DeclarativeActions {
                publish: publish_action,
                status: None,
                auth_check: None,
            },
            custom_tools,
        }
    }
}

fn infer_base_url(session: &RecorderSession) -> String {
    let candidate = session
        .exchanges
        .first()
        .map(|e| e.request.url.as_str())
        .unwrap_or(session.target_url.as_str());
    if let Ok(u) = Url::parse(candidate) {
        let mut origin = format!("{}://{}", u.scheme(), u.host_str().unwrap_or("localhost"));
        if let Some(port) = u.port() {
            origin.push(':');
            origin.push_str(&port.to_string());
        }
        origin
    } else {
        session.target_url.clone()
    }
}

fn infer_auth_probe(session: &RecorderSession, base_url: &str) -> Option<AuthProbeConfig> {
    let probe_ex = session.exchanges.iter().find(|e| {
        if !e.request.method.eq_ignore_ascii_case("GET") {
            return false;
        }
        let p = path_of(&e.request.url).to_ascii_lowercase();
        p.contains("me")
            || p.contains("auth")
            || p.contains("profile")
            || p.contains("user")
            || p.contains("session")
    })?;

    let mut headers = BTreeMap::new();
    for h in &probe_ex.request.required_session_headers {
        headers.insert(h.clone(), format!("{{{{session.header.{h}}}}}"));
    }

    let expected_status = probe_ex.response.as_ref().map(|r| r.status).unwrap_or(200);
    let url = relative_or_full(&probe_ex.request.url, base_url);

    Some(AuthProbeConfig {
        url,
        method: "GET".to_string(),
        expected_status,
        json_assert_pointer: None,
        json_assert_equals: None,
        login_url_patterns: vec!["/login".to_string(), "/signin".to_string()],
        headers,
    })
}

fn pick_publish_exchange(session: &RecorderSession) -> Option<&RecordedExchange> {
    session
        .exchanges
        .iter()
        .rev()
        .find(|e| {
            matches!(
                e.request.method.to_ascii_uppercase().as_str(),
                "POST" | "PUT" | "PATCH"
            )
        })
        .or_else(|| session.exchanges.last())
}

fn build_step_and_schema(
    ex: &RecordedExchange,
    base_url: &str,
    step_id: &str,
) -> (HttpStepDef, Value, BTreeMap<String, String>) {
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut query = BTreeMap::new();
    let mut path = relative_or_full(&ex.request.url, base_url);

    if let Ok(parsed) = Url::parse(&ex.request.url) {
        let query_pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if !query_pairs.is_empty() {
            path = parsed.path().to_string();
            for (k, v) in query_pairs {
                let schema_type = infer_json_type_from_str(&v);
                properties.insert(k.clone(), json!({ "type": schema_type }));
                required.push(Value::String(k.clone()));
                query.insert(k.clone(), format!("{{{{input.{k}}}}}"));
            }
        }
    }

    let mut headers = BTreeMap::new();
    for h in &ex.request.required_session_headers {
        headers.insert(h.clone(), format!("{{{{session.header.{h}}}}}"));
    }

    let body = ex.request.body.as_deref().map(|raw_body| {
        let ct = ex
            .request
            .content_type
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        if ct.contains("application/json") || raw_body.trim_start().starts_with('{') {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw_body) {
                let mut tmpl_obj = Map::new();
                for (k, v) in obj {
                    properties.insert(k.clone(), json!({ "type": json_value_type(&v) }));
                    required.push(Value::String(k.clone()));
                    tmpl_obj.insert(k.clone(), Value::String(format!("{{{{input.{k}}}}}")));
                }
                return RequestBodySpec::Json {
                    value: Value::Object(tmpl_obj),
                };
            }
        }
        if ct.contains("application/x-www-form-urlencoded") {
            let mut fields = BTreeMap::new();
            for (k, v) in url::form_urlencoded::parse(raw_body.as_bytes()) {
                let key = k.into_owned();
                let val = v.into_owned();
                properties.insert(
                    key.clone(),
                    json!({ "type": infer_json_type_from_str(&val) }),
                );
                required.push(Value::String(key.clone()));
                fields.insert(key.clone(), format!("{{{{input.{key}}}}}"));
            }
            return RequestBodySpec::Form { fields };
        }
        RequestBodySpec::Raw {
            content_type: ex
                .request
                .content_type
                .clone()
                .unwrap_or_else(|| "text/plain".into()),
            body: raw_body.to_string(),
        }
    });

    let (extract, output_mapping) = infer_extractions(ex, step_id);

    let step = HttpStepDef {
        id: step_id.to_string(),
        method: ex.request.method.to_ascii_uppercase(),
        url: path,
        query,
        headers,
        body,
        in_page_fetch: false,
        expected_statuses: vec![ex.response.as_ref().map(|r| r.status).unwrap_or(200)],
        extract,
    };

    required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    required.dedup();
    let schema = json!({
        "type": "object",
        "properties": Value::Object(properties),
        "required": Value::Array(required),
    });

    (step, schema, output_mapping)
}

fn infer_extractions(
    ex: &RecordedExchange,
    step_id: &str,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut extract = BTreeMap::new();
    let mut output_mapping = BTreeMap::new();

    let Some(resp_body) = ex.response.as_ref().and_then(|r| r.body.as_deref()) else {
        return (extract, output_mapping);
    };
    let Ok(val) = serde_json::from_str::<Value>(resp_body) else {
        return (extract, output_mapping);
    };

    let candidates: &[(&str, &str, Option<&str>)] = &[
        ("id", "/id", Some("remote_item_id")),
        ("post_id", "/post_id", Some("remote_item_id")),
        ("article_id", "/article_id", Some("remote_item_id")),
        ("data_id", "/data/id", Some("remote_item_id")),
        ("url", "/url", Some("remote_url")),
        ("data_url", "/data/url", Some("remote_url")),
        ("status", "/status", None),
    ];

    for (name, pointer, map_to) in candidates {
        if val.pointer(pointer).is_some() {
            extract.insert((*name).to_string(), (*pointer).to_string());
            if let Some(target) = map_to {
                output_mapping
                    .entry((*target).to_string())
                    .or_insert_with(|| format!("{{{{steps.{step_id}.{name}}}}}"));
            }
        }
    }

    (extract, output_mapping)
}

fn default_dom_fallback(base_url: &str) -> Vec<DomStepDef> {
    vec![
        DomStepDef::Goto {
            url: base_url.to_string(),
        },
        DomStepDef::DetectCaptchaOrRisk {
            selectors: vec![
                ".captcha".into(),
                ".geetest_panel".into(),
                "#captcha".into(),
            ],
            keywords: vec!["验证码".into(), "captcha".into(), "人机验证".into()],
        },
    ]
}

fn relative_or_full(url: &str, base_url: &str) -> String {
    if let Some(stripped) = url.strip_prefix(base_url) {
        if stripped.is_empty() {
            "/".to_string()
        } else {
            stripped.to_string()
        }
    } else {
        url.to_string()
    }
}

fn path_of(url: &str) -> String {
    Url::parse(url)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| url.to_string())
}

fn json_value_type(v: &Value) -> &'static str {
    match v {
        Value::String(_) => "string",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::Null => "string",
    }
}

fn infer_json_type_from_str(s: &str) -> &'static str {
    if s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("false") {
        "boolean"
    } else if s.parse::<i64>().is_ok() {
        "integer"
    } else if s.parse::<f64>().is_ok() {
        "number"
    } else {
        "string"
    }
}
