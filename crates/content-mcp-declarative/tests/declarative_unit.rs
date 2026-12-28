use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::{routing::post, Json, Router};
use content_mcp_core::{
    ContentKind, ContentPublishRequest, CoreError, CoreResult, ExecutionTier, PlatformPlugin,
    PluginRegistry, PublishMode,
};
use content_mcp_declarative::{
    render_http_step, DeclarativePlugin, DeclarativePluginLoader, DeclarativePluginManifest,
    DomDriver, HttpStepDef, MultipartFieldSpec, PluginHotReloader, RequestBodySpec,
    TemplateContext,
};
use serde_json::{json, Value};
use tempfile::tempdir;

#[derive(Default)]
struct MockDomDriver {
    actions: Mutex<Vec<String>>,
    captcha_reason: Option<String>,
}

#[async_trait]
impl DomDriver for MockDomDriver {
    async fn goto(&self, url: &str) -> CoreResult<()> {
        self.actions.lock().unwrap().push(format!("goto:{url}"));
        Ok(())
    }
    async fn wait_selector(&self, selector: &str, _timeout_ms: u64) -> CoreResult<()> {
        self.actions
            .lock()
            .unwrap()
            .push(format!("wait:{selector}"));
        Ok(())
    }
    async fn fill(&self, selector: &str, value: &str) -> CoreResult<()> {
        self.actions
            .lock()
            .unwrap()
            .push(format!("fill:{selector}={value}"));
        Ok(())
    }
    async fn click(&self, selector: &str) -> CoreResult<()> {
        self.actions
            .lock()
            .unwrap()
            .push(format!("click:{selector}"));
        Ok(())
    }
    async fn upload_file(&self, selector: &str, file_path: &str) -> CoreResult<()> {
        self.actions
            .lock()
            .unwrap()
            .push(format!("upload:{selector}={file_path}"));
        Ok(())
    }
    async fn extract_text(&self, _selector: &str) -> CoreResult<String> {
        Ok("dom-post-99".to_string())
    }
    async fn detect_captcha_or_risk(
        &self,
        _selectors: &[String],
        _keywords: &[String],
    ) -> CoreResult<Option<String>> {
        Ok(self.captcha_reason.clone())
    }
}

#[test]
fn loads_builtin_generic_cms_example_yaml() {
    let example_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins/generic-cms.yaml");
    let manifest = DeclarativePluginLoader::load_file(&example_path)
        .expect("examples/plugins/generic-cms.yaml should be valid");
    assert_eq!(manifest.id, "generic-cms");
    assert!(manifest.actions.publish.is_some());
    assert!(manifest.actions.status.is_some());
    assert!(manifest.actions.auth_check.is_some());
    assert_eq!(manifest.custom_tools.len(), 2);
}

#[test]
fn renders_form_and_multipart_bodies_safely() {
    let ctx = TemplateContext::from_input_value(&json!({
        "title": "Hello CMS",
        "body": "World",
        "file_name": "note.txt"
    }))
    .with_session_headers(BTreeMap::from([(
        "Authorization".into(),
        "Bearer super-secret-token".into(),
    )]));

    let form_step = HttpStepDef {
        id: "f1".into(),
        method: "POST".into(),
        url: "/submit".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::from([(
            "Authorization".into(),
            "{{session.header.authorization}}".into(),
        )]),
        body: Some(RequestBodySpec::Form {
            fields: BTreeMap::from([("title".into(), "{{input.title}}".into())]),
        }),
        in_page_fetch: false,
        expected_statuses: vec![200],
        extract: BTreeMap::new(),
    };
    let rendered = render_http_step("https://example.test", &form_step, &ctx).unwrap();
    assert_eq!(
        rendered.content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    assert!(String::from_utf8_lossy(&rendered.body_bytes).contains("title=Hello+CMS"));
    assert!(!rendered.redacted_summary().contains("super-secret-token"));
    assert!(rendered.redacted_summary().contains("[REDACTED]"));

    let mp_step = HttpStepDef {
        id: "m1".into(),
        method: "POST".into(),
        url: "/upload".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: Some(RequestBodySpec::Multipart {
            fields: vec![MultipartFieldSpec {
                name: "file".into(),
                value: "{{input.body}}".into(),
                filename: Some("{{input.file_name}}".into()),
                content_type: Some("text/plain".into()),
            }],
        }),
        in_page_fetch: false,
        expected_statuses: vec![200],
        extract: BTreeMap::new(),
    };
    let mp = render_http_step("https://example.test", &mp_step, &ctx).unwrap();
    assert!(mp
        .content_type
        .as_deref()
        .unwrap()
        .starts_with("multipart/form-data; boundary="));
    let mp_str = String::from_utf8_lossy(&mp.body_bytes);
    assert!(mp_str.contains("filename=\"note.txt\""));
    assert!(mp_str.contains("World"));
}

#[tokio::test]
async fn l2_multistep_publish_and_l3_captcha_suspension() {
    let app = Router::new()
        .route(
            "/api/draft",
            post(|Json(body): Json<Value>| async move {
                Json(json!({ "data": { "id": "d_100", "title": body["title"] } }))
            }),
        )
        .route(
            "/api/publish",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "id": body["draft_id"],
                    "url": format!("https://mock.cms/posts/{}", body["draft_id"].as_str().unwrap_or(""))
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let yaml = format!(
        r##"
id: mock-cms
display_name: Mock CMS
version: "1.0.0"
base_url: http://{addr}
actions:
  publish:
    steps:
      - id: draft
        method: POST
        url: /api/draft
        body:
          type: json
          value:
            title: "{{{{input.title}}}}"
        extract:
          draft_id: $.data.id
      - id: publish
        method: POST
        url: /api/publish
        body:
          type: json
          value:
            draft_id: "{{{{steps.draft.draft_id}}}}"
        extract:
          post_id: /id
          post_url: /url
    dom_fallback:
      - op: goto
        url: http://{addr}/editor
      - op: detect_captcha_or_risk
        selectors: [".captcha"]
        keywords: ["验证码"]
      - op: fill
        selector: "#title"
        value: "{{{{input.title}}}}"
    output_mapping:
      remote_item_id: "{{{{steps.publish.post_id}}}}"
      remote_url: "{{{{steps.publish.post_url}}}}"
"##
    );

    let manifest = DeclarativePluginManifest::from_yaml(&yaml).unwrap();
    let plugin =
        DeclarativePlugin::new(manifest.clone()).with_dom_driver(Arc::new(MockDomDriver {
            actions: Mutex::new(Vec::new()),
            captcha_reason: Some("geetest slider visible".into()),
        }));

    let req = ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "a1".into(),
        platform: "mock-cms".into(),
        kind: ContentKind::Article,
        title: "Two-step post".into(),
        description: "hello".into(),
        hashtags: vec![],
        media: vec![],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: Value::Null,
    };

    let l2_res = plugin
        .publish("task-1", ExecutionTier::L2NetworkProtocol, &req)
        .await
        .unwrap();
    assert_eq!(l2_res.remote_item_id.as_deref(), Some("d_100"));
    assert_eq!(
        l2_res.remote_url.as_deref(),
        Some("https://mock.cms/posts/d_100")
    );

    let l3_err = plugin
        .publish("task-2", ExecutionTier::L3BrowserDom, &req)
        .await
        .expect_err("captcha MUST return InterventionRequired");
    assert!(matches!(l3_err, CoreError::InterventionRequired(_)));
}

#[test]
fn hot_reloader_loads_updates_and_removes_plugins() {
    let dir = tempdir().unwrap();
    let registry = PluginRegistry::new();
    let reloader = PluginHotReloader::new(dir.path().to_path_buf(), registry.clone());

    let p = dir.path().join("demo.yaml");
    std::fs::write(
        &p,
        r#"
id: demo-site
display_name: Demo Site v1
version: "1.0.0"
base_url: https://demo.example
custom_tools:
  - name: demo_site__old_tool
    description: Old
    input_schema: { type: object, properties: {} }
    steps:
      - id: s1
        method: GET
        url: /v1
"#,
    )
    .unwrap();

    let r1 = reloader.reload_now().unwrap();
    assert_eq!(r1.loaded, vec!["demo-site"]);
    assert!(registry
        .find_platform_for_tool("demo_site__old_tool")
        .is_some());

    std::fs::write(
        &p,
        r#"
id: demo-site
display_name: Demo Site v2
version: "2.0.0"
base_url: https://demo.example
custom_tools:
  - name: demo_site__new_tool
    description: New
    input_schema: { type: object, properties: {} }
    steps:
      - id: s1
        method: GET
        url: /v2
"#,
    )
    .unwrap();

    let r2 = reloader.reload_now().unwrap();
    assert_eq!(r2.reloaded, vec!["demo-site"]);
    assert!(registry
        .find_platform_for_tool("demo_site__old_tool")
        .is_none());
    assert!(registry
        .find_platform_for_tool("demo_site__new_tool")
        .is_some());

    std::fs::remove_file(&p).unwrap();
    let r3 = reloader.reload_now().unwrap();
    assert_eq!(r3.removed, vec!["demo-site"]);
    assert!(registry.get_plugin("demo-site").is_none());
}
