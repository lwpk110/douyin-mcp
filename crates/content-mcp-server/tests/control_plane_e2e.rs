use std::sync::Arc;
use std::time::Duration;

use content_mcp_core::{MediaCache, PluginRegistry};
use content_mcp_node::{NodeConfig, NodeRuntime};
use content_mcp_plugin_douyin::DouyinPlugin;
use content_mcp_server::spawn_control_plane;
use content_mcp_storage::{SqliteStorage, Storage};
use douyin_mcp_browser::{
    AccountId, BrowserDriver, BrowserDriverFactory, BrowserResult, MockBrowserDriver,
    MockPageState, CREATOR_UPLOAD_URL,
};
use reqwest::StatusCode;
use rmcp::{
    model::{CallToolRequestParams, ContentBlock},
    transport::streamable_http_client::StreamableHttpClientTransportConfig,
    transport::StreamableHttpClientTransport,
    ServiceExt,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

struct TestMockFactory;

#[async_trait::async_trait]
impl BrowserDriverFactory for TestMockFactory {
    async fn create_driver(
        &self,
        _account_id: &AccountId,
        _profile_dir: &std::path::Path,
        _cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>> {
        Ok(Box::new(MockBrowserDriver::with_state(MockPageState::new(
            CREATOR_UPLOAD_URL,
            "上传视频",
        ))))
    }
}

fn extract_json(res: &rmcp::model::CallToolResult) -> Value {
    let text = res
        .content
        .iter()
        .find_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .expect("expected text content block");
    serde_json::from_str(text).expect("valid json text")
}

#[tokio::test]
async fn control_plane_and_reverse_ws_node_end_to_end() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempdir().unwrap();

    // 1. Setup SQLite storage with tenant & API key.
    let storage: Arc<dyn Storage> =
        Arc::new(SqliteStorage::open(dir.path().join("cp.db")).unwrap());
    storage
        .upsert_tenant("tenant_1", "Tenant One")
        .await
        .unwrap();
    storage
        .create_api_key("tenant_1", "sk-tenant-one", "test")
        .await
        .unwrap();

    let cp_registry = PluginRegistry::new();
    let handle = spawn_control_plane(
        "127.0.0.1:0",
        Arc::clone(&storage),
        cp_registry,
        "node-secret".into(),
        "tenant_1".into(),
    )
    .await
    .unwrap();

    // 2. Verify auth rejection on /mcp without API key.
    let http = reqwest::Client::new();
    let unauth = http.get(&handle.mcp_url).send().await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let bad_key = http
        .get(&handle.mcp_url)
        .header("authorization", "Bearer wrong-key")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_key.status(), StatusCode::UNAUTHORIZED);

    // 3. Start execution node with mock Douyin plugin connecting outbound to /ws/node.
    let node_data = dir.path().join("node_data");
    let media_cache = Arc::new(MediaCache::new(node_data.join("media_cache")).unwrap());
    let douyin_plugin = Arc::new(
        DouyinPlugin::new(node_data.clone(), Arc::new(TestMockFactory), media_cache).unwrap(),
    );
    let node_registry = PluginRegistry::new();
    node_registry.register_plugin(douyin_plugin).unwrap();

    let node_rt = NodeRuntime::with_registry(
        NodeConfig {
            server_ws_url: handle.ws_node_url.clone(),
            node_id: "node-alpha".into(),
            node_token: "node-secret".into(),
            data_dir: node_data,
            heartbeat_interval: Duration::from_secs(30),
            reconnect_backoff: Duration::from_millis(100),
            supports_headed_browser: true,
        },
        node_registry,
    )
    .unwrap();

    let node_cancel = CancellationToken::new();
    let node_cancel_bg = node_cancel.clone();
    let node_task = tokio::spawn(async move {
        node_rt.run_until_cancelled(node_cancel_bg).await;
    });

    // Wait briefly until node registers.
    let mut registered = false;
    for _ in 0..40 {
        if handle
            .state
            .hub
            .online_node_ids()
            .await
            .contains(&"node-alpha".to_string())
        {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(registered, "node-alpha did not register over reverse WS");

    // 4. Connect Streamable HTTP MCP client with tenant API key.
    let mut transport_cfg = StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.clone());
    transport_cfg = transport_cfg.auth_header("sk-tenant-one");
    let transport = StreamableHttpClientTransport::from_config(transport_cfg);
    let client = ().serve(transport).await.unwrap();

    let tools = client.list_tools(None).await.unwrap();
    let tool_names: Vec<&str> = tools.tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(tool_names.contains(&"platform_list"));
    assert!(tool_names.contains(&"node_list"));
    assert!(tool_names.contains(&"account_auth_start"));
    assert!(tool_names.contains(&"content_publish"));

    // Check node_list sees node-alpha.
    let nodes_res = client
        .call_tool(CallToolRequestParams::new("node_list"))
        .await
        .unwrap();
    let nodes_json = extract_json(&nodes_res);
    assert_eq!(nodes_json["nodes"][0]["node_id"], "node-alpha");

    // Start async auth session (binds account -> node-alpha affinity).
    let auth_res = client
        .call_tool(
            CallToolRequestParams::new("account_auth_start").with_arguments(
                json!({
                    "account_id": "acct_dy_1",
                    "platform": "douyin"
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await
        .unwrap();
    let auth_json = extract_json(&auth_res);
    assert_eq!(auth_json["node_id"], "node-alpha");
    let auth_session_id = auth_json["auth_session_id"].as_str().unwrap().to_string();

    // Query auth status.
    let auth_st_res = client
        .call_tool(
            CallToolRequestParams::new("account_auth_status").with_arguments(
                json!({ "auth_session_id": auth_session_id })
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    let auth_st_json = extract_json(&auth_st_res);
    assert_eq!(auth_st_json["status"], "awaiting_user_action");

    // Create sample local video file.
    let video_file = dir.path().join("sample.mp4");
    std::fs::write(&video_file, b"sample-video-data").unwrap();

    // Publish via legacy alias `douyin_publish_video` -> `content_publish`.
    let pub_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_publish_video").with_arguments(
                json!({
                    "account_id": "acct_dy_1",
                    "title": "E2E video",
                    "description": "from reverse WS node",
                    "hashtags": ["mcp", "rust"],
                    "media": [{ "type": "local_path", "path": video_file.to_string_lossy() }],
                    "idempotency_key": "idem-e2e-1"
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await
        .unwrap();
    let pub_json = extract_json(&pub_res);
    assert_eq!(pub_json["deduplicated"], false);
    assert_eq!(pub_json["node_id"], "node-alpha");
    let task_id = pub_json["task_id"].as_str().unwrap().to_string();

    // Repeat with same idempotency_key -> deduplicated=true.
    let dup_res = client
        .call_tool(
            CallToolRequestParams::new("content_publish").with_arguments(
                json!({
                    "account_id": "acct_dy_1",
                    "platform": "douyin",
                    "title": "E2E video",
                    "media": [{ "type": "local_path", "path": video_file.to_string_lossy() }],
                    "idempotency_key": "idem-e2e-1"
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await
        .unwrap();
    let dup_json = extract_json(&dup_res);
    assert_eq!(dup_json["deduplicated"], true);

    // Query task status.
    let status_res = client
        .call_tool(
            CallToolRequestParams::new("content_publish_status")
                .with_arguments(json!({ "task_id": task_id }).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    let status_json = extract_json(&status_res);
    assert_eq!(status_json["task_id"], task_id);

    // Invoke dynamic plugin custom tool routed through reverse WS node.
    let custom_res = client
        .call_tool(CallToolRequestParams::new("douyin_plugin_capabilities"))
        .await
        .unwrap();
    let custom_json = extract_json(&custom_res);
    assert_eq!(custom_json["platform"], "douyin");

    let _ = client.cancel().await;
    node_cancel.cancel();
    let _ = node_task.await;
    handle.shutdown().await;
}
