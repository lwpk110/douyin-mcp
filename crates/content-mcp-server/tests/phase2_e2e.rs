use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    routing::{get, post},
    Json, Router,
};
use content_mcp_core::PluginRegistry;
use content_mcp_external_plugin::{
    ExternalPluginEntry, ExternalPluginManager, ExternalPluginsConfig, ExternalTransportConfig,
};
use content_mcp_server::{spawn_control_plane_with_options, ControlPlaneOptions};
use content_mcp_storage::{SqliteStorage, Storage};
use rmcp::{
    model::{CallToolRequestParams, ContentBlock},
    transport::streamable_http_client::StreamableHttpClientTransportConfig,
    transport::StreamableHttpClientTransport,
    ServiceExt,
};
use serde_json::{json, Value};
use tempfile::tempdir;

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

/// 1. Full Web-to-MCP closed-loop E2E:
///    Mock no-API CMS -> record CDP traffic -> refine YAML -> verify no secrets leaked
///    -> validate dry-run -> hot-register -> visible in MCP `tools/list` -> invoked via `tools/call`!
#[tokio::test]
async fn web_to_mcp_closed_loop_e2e() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempdir().unwrap();

    // Start local mock no-API CMS HTTP server.
    let published = Arc::new(Mutex::new(Vec::<Value>::new()));
    let published_bg = Arc::clone(&published);
    let cms_app = Router::new()
        .route(
            "/api/v1/auth/me",
            get(|| async { Json(json!({ "authenticated": true, "user": "editor" })) }),
        )
        .route(
            "/api/v1/articles",
            post(move |Json(body): Json<Value>| {
                let store = Arc::clone(&published_bg);
                async move {
                    let id = format!("cms_{}", store.lock().unwrap().len() + 1);
                    store.lock().unwrap().push(body.clone());
                    (
                        axum::http::StatusCode::CREATED,
                        Json(json!({
                            "data": {
                                "id": id,
                                "url": format!("https://mock-cms.local/articles/{id}"),
                                "title": body["title"],
                            }
                        })),
                    )
                }
            }),
        );
    let cms_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cms_addr = cms_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(cms_listener, cms_app).await;
    });

    // Start control plane with hot-reload declarative plugin directory.
    let decl_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&decl_dir).unwrap();

    let storage: Arc<dyn Storage> =
        Arc::new(SqliteStorage::open(dir.path().join("cp.db")).unwrap());
    storage.upsert_tenant("t1", "Tenant 1").await.unwrap();
    storage
        .create_api_key("t1", "sk-phase2", "test")
        .await
        .unwrap();

    let handle = spawn_control_plane_with_options(
        "127.0.0.1:0",
        storage,
        PluginRegistry::new(),
        "node-tok".into(),
        "t1".into(),
        ControlPlaneOptions {
            declarative_dir: Some(decl_dir.clone()),
            external_plugins_config: None,
            reload_interval: None,
        },
    )
    .await
    .unwrap();

    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.clone())
            .auth_header("sk-phase2"),
    );
    let client = ().serve(transport).await.unwrap();

    // Verify Phase 2 tools are exposed.
    let initial_tools: Vec<String> = client
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    for expected in [
        "recorder_session_start",
        "recorder_session_stop",
        "recorder_export_template",
        "plugin_declarative_validate",
        "plugin_declarative_register",
        "plugin_declarative_reload",
        "plugin_list",
    ] {
        assert!(
            initial_tools.contains(&expected.to_string()),
            "missing Phase 2 tool '{expected}'"
        );
    }

    // Step A: start recording session.
    let start_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("recorder_session_start").with_arguments(
                    json!({ "target_url": format!("http://{cms_addr}") })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    let session_id = start_json["session_id"].as_str().unwrap().to_string();

    // Step B: stop recording with simulated CDP events (static asset + auth probe + publish).
    let stop_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("recorder_session_stop").with_arguments(
                    json!({
                        "session_id": session_id,
                        "cdp_events": [
                            {
                                "method": "Network.requestWillBeSent",
                                "params": {
                                    "requestId": "static-1",
                                    "type": "Image",
                                    "request": { "method": "GET", "url": format!("http://{cms_addr}/bg.png"), "headers": {} }
                                }
                            },
                            {
                                "method": "Network.requestWillBeSent",
                                "params": {
                                    "requestId": "auth-1",
                                    "type": "Fetch",
                                    "request": {
                                        "method": "GET",
                                        "url": format!("http://{cms_addr}/api/v1/auth/me"),
                                        "headers": { "Cookie": "sid=SUPER_SECRET_COOKIE_12345" }
                                    }
                                }
                            },
                            {
                                "method": "Network.responseReceived",
                                "params": {
                                    "requestId": "auth-1",
                                    "response": { "status": 200, "mimeType": "application/json", "headers": {} },
                                    "body": "{\"authenticated\":true}"
                                }
                            },
                            {
                                "method": "Network.requestWillBeSent",
                                "params": {
                                    "requestId": "pub-1",
                                    "type": "Fetch",
                                    "request": {
                                        "method": "POST",
                                        "url": format!("http://{cms_addr}/api/v1/articles"),
                                        "headers": {
                                            "Content-Type": "application/json",
                                            "X-CSRF-Token": "SECRET_CSRF_TOKEN_999"
                                        },
                                        "postData": "{\"title\":\"Sample\",\"content\":\"Hello\"}"
                                    }
                                }
                            },
                            {
                                "method": "Network.responseReceived",
                                "params": {
                                    "requestId": "pub-1",
                                    "response": { "status": 201, "mimeType": "application/json", "headers": {} },
                                    "body": "{\"data\":{\"id\":\"cms_0\",\"url\":\"https://mock-cms.local/articles/cms_0\"}}"
                                }
                            }
                        ]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(stop_json["exchange_count"], 2);

    // Step C: refine into YAML template & verify NO leaked secrets.
    let export_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("recorder_export_template").with_arguments(
                    json!({
                        "session_id": session_id,
                        "plugin_id": "mock-web-cms",
                        "display_name": "Mock Web CMS",
                        "format": "yaml"
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(export_json["valid"], true);
    let template_yaml = export_json["template"].as_str().unwrap().to_string();
    assert!(!template_yaml.contains("SUPER_SECRET_COOKIE_12345"));
    assert!(!template_yaml.contains("SECRET_CSRF_TOKEN_999"));

    // For runtime calling without an attached live cookie store, strip required session headers in this test.
    let runnable_yaml = template_yaml
        .replace("cookie: '{{session.header.cookie}}'", "")
        .replace("x-csrf-token: '{{session.header.x-csrf-token}}'", "");

    // Step D: validate with dry-run sample input.
    let validate_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("plugin_declarative_validate").with_arguments(
                    json!({
                        "manifest": runnable_yaml,
                        "format": "yaml",
                        "sample_input": { "title": "Dry Run", "content": "Test" }
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(validate_json["valid"], true);

    // Step E: hot-register into control plane & persist to declarative dir.
    let reg_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("plugin_declarative_register").with_arguments(
                    json!({
                        "manifest": runnable_yaml,
                        "format": "yaml",
                        "persist": true
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(reg_json["registered"], true);
    assert!(decl_dir.join("mock-web-cms.yaml").exists());

    // Step F: verify the new dynamic tool is IMMEDIATELY visible in MCP `tools/list`.
    let updated_tools: Vec<String> = client
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(
        updated_tools.contains(&"mock_web_cms__publish".to_string()),
        "hot-registered tool missing from tools/list: {updated_tools:?}"
    );

    // Step G: call the new tool via standard MCP `tools/call` and verify Mock CMS received the article!
    let call_json = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("mock_web_cms__publish").with_arguments(
                    json!({
                        "title": "Published via Web-to-MCP",
                        "content": "Zero manual API glue!"
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(call_json["extracted"]["remote_item_id"], "cms_1");
    assert_eq!(
        call_json["extracted"]["remote_url"],
        "https://mock-cms.local/articles/cms_1"
    );
    assert_eq!(published.lock().unwrap().len(), 1);
    assert_eq!(
        published.lock().unwrap()[0]["title"],
        "Published via Web-to-MCP"
    );

    // Verify plugin_list reports the declarative plugin.
    let plist_json = extract_json(
        &client
            .call_tool(CallToolRequestParams::new("plugin_list"))
            .await
            .unwrap(),
    );
    let ids: Vec<&str> = plist_json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(ids.contains(&"mock-web-cms"));

    let _ = client.cancel().await;
    handle.shutdown().await;
}

/// 2. External MCP plugin integration test (both Streamable HTTP AND stdio subprocess).
#[tokio::test]
async fn external_mcp_plugins_http_and_stdio_e2e() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempdir().unwrap();

    // A) Start a mock external Streamable HTTP MCP server.
    let ext_http_app = Router::new().route(
        "/mcp",
        post(|Json(req): Json<Value>| async move {
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "ext-http-mock", "version": "1.0.0" }
                }),
                "tools/list" => json!({
                    "tools": [{
                        "name": "ping",
                        "description": "Echo via external HTTP MCP plugin",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "msg": { "type": "string" } }
                        }
                    }]
                }),
                "tools/call" => {
                    let msg = req
                        .pointer("/params/arguments/msg")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    json!({
                        "content": [{ "type": "text", "text": format!("http-pong:{msg}") }]
                    })
                }
                _ => Value::Null,
            };
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
        }),
    );
    let ext_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ext_addr = ext_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(ext_listener, ext_http_app).await;
    });

    // B) Write a tiny shell-based stdio MCP server script.
    let script_path = dir.path().join("mock_stdio_mcp.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"ext-stdio-mock","version":"1.0.0"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo via stdio MCP plugin","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"stdio-echo-ok"}]}}\n' "$id"
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Mount both external plugins into the control plane registry.
    let registry = PluginRegistry::new();
    let manager = ExternalPluginManager::new();
    let cfg = ExternalPluginsConfig {
        plugins: vec![
            ExternalPluginEntry {
                id: "ext-http".into(),
                display_name: "External HTTP Demo".into(),
                tool_prefix: Some("ext_http".into()),
                supported_content_kinds: vec![],
                timeout_secs: 10,
                auto_restart: false,
                enabled: Some(true),
                transport: ExternalTransportConfig::StreamableHttp {
                    url: format!("http://{ext_addr}/mcp"),
                    headers: BTreeMap::new(),
                },
            },
            ExternalPluginEntry {
                id: "ext-stdio".into(),
                display_name: "External Stdio Demo".into(),
                tool_prefix: Some("ext_stdio".into()),
                supported_content_kinds: vec![],
                timeout_secs: 10,
                auto_restart: true,
                enabled: Some(true),
                transport: ExternalTransportConfig::Stdio {
                    command: script_path.to_string_lossy().to_string(),
                    args: vec![],
                    env: BTreeMap::new(),
                    cwd: None,
                },
            },
        ],
    };
    let mounted = manager.mount_config(&cfg, &registry).await.unwrap();
    assert_eq!(mounted, vec!["ext-http", "ext-stdio"]);

    let storage: Arc<dyn Storage> =
        Arc::new(SqliteStorage::open(dir.path().join("ext.db")).unwrap());
    storage.upsert_tenant("t1", "Tenant 1").await.unwrap();
    storage
        .create_api_key("t1", "sk-ext", "test")
        .await
        .unwrap();

    let handle = spawn_control_plane_with_options(
        "127.0.0.1:0",
        storage,
        registry,
        "node-tok".into(),
        "t1".into(),
        ControlPlaneOptions::default(),
    )
    .await
    .unwrap();

    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.clone()).auth_header("sk-ext"),
    );
    let client = ().serve(transport).await.unwrap();

    let tools: Vec<String> = client
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert!(tools.contains(&"ext_http__ping".to_string()));
    assert!(tools.contains(&"ext_stdio__echo".to_string()));

    let http_res = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("ext_http__ping")
                    .with_arguments(json!({ "msg": "hello" }).as_object().unwrap().clone()),
            )
            .await
            .unwrap(),
    );
    assert_eq!(http_res["result"]["content"][0]["text"], "http-pong:hello");

    let stdio_res = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("ext_stdio__echo")
                    .with_arguments(json!({ "text": "world" }).as_object().unwrap().clone()),
            )
            .await
            .unwrap(),
    );
    assert_eq!(stdio_res["result"]["content"][0]["text"], "stdio-echo-ok");

    let _ = client.cancel().await;
    manager.shutdown_all().await;
    handle.shutdown().await;
}
