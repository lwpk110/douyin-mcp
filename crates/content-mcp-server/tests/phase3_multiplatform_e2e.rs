use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    routing::{get, post},
    Json, Router,
};
use content_mcp_core::{
    ContentKind, CoreError, CoreResult, MediaCache, PluginRegistry, PublishTaskStatus,
};
use content_mcp_node::{NodeConfig, NodeRuntime};
use content_mcp_plugin_baijiahao::{
    BaijiahaoPlugin, BjhContentPayload, BjhDomDriver, BjhProtocolTransport, BjhPublishOutcome,
};
use content_mcp_plugin_douyin::DouyinPlugin;
use content_mcp_plugin_wechat::{
    ChannelsContentPayload, ChannelsDomDriver, ChannelsProtocolTransport, ChannelsPublishOutcome,
    WechatChannelsPlugin, WechatMpDomDriver, WechatMpOfficialConfig, WechatMpPayload,
    WechatMpPlugin, WechatMpProtocolTransport, WechatMpPublishOutcome,
};
use content_mcp_plugin_xiaohongshu::{
    XhsDomDriver, XhsNotePayload, XhsProtocolTransport, XhsPublishOutcome, XiaohongshuPlugin,
};
use content_mcp_server::spawn_control_plane;
use content_mcp_storage::{SqliteStorage, Storage};
use douyin_mcp_browser::{
    AccountId, BrowserDriver, BrowserDriverFactory, BrowserResult, MockBrowserDriver,
    MockPageState, CREATOR_UPLOAD_URL,
};
use rmcp::{
    model::{CallToolRequestParams, ContentBlock},
    transport::streamable_http_client::StreamableHttpClientTransportConfig,
    transport::StreamableHttpClientTransport,
    ServiceExt,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

struct DyMockFactory;

#[async_trait]
impl BrowserDriverFactory for DyMockFactory {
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

struct XhsMockL2 {
    require_captcha: Arc<AtomicBool>,
}

#[async_trait]
impl XhsProtocolTransport for XhsMockL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn upload_media(
        &self,
        _account_id: &str,
        kind: ContentKind,
        _path: &Path,
    ) -> CoreResult<String> {
        Ok(format!("xhs_media_{}", kind.as_str()))
    }

    async fn submit_note(
        &self,
        payload: &XhsNotePayload,
        _ids: &[String],
    ) -> CoreResult<XhsPublishOutcome> {
        if self.require_captcha.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "滑块验证风控拦截，等待人工处理".into(),
            ));
        }
        Ok(XhsPublishOutcome {
            note_id: Some("xhs_e2e_1".into()),
            note_url: Some("https://www.xiaohongshu.com/explore/xhs_e2e_1".into()),
            message: format!("xhs ok ({})", payload.kind.as_str()),
            metadata: json!({ "platform": "xiaohongshu" }),
        })
    }
}

struct XhsMockL3;

#[async_trait]
impl XhsDomDriver for XhsMockL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &XhsNotePayload,
    ) -> CoreResult<XhsPublishOutcome> {
        Ok(XhsPublishOutcome {
            note_id: Some("xhs_dom_1".into()),
            note_url: None,
            message: "xhs dom ok".into(),
            metadata: json!({}),
        })
    }
}

struct BjhMockL2;

#[async_trait]
impl BjhProtocolTransport for BjhMockL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn upload_media(
        &self,
        _account_id: &str,
        kind: ContentKind,
        _path: &Path,
    ) -> CoreResult<String> {
        Ok(format!("bjh_media_{}", kind.as_str()))
    }

    async fn submit_content(
        &self,
        payload: &BjhContentPayload,
        _ids: &[String],
    ) -> CoreResult<BjhPublishOutcome> {
        Ok(BjhPublishOutcome {
            item_id: Some("bjh_e2e_1".into()),
            item_url: Some("https://baijiahao.baidu.com/s?id=e2e1".into()),
            message: format!("bjh ok ({})", payload.kind.as_str()),
            metadata: json!({ "platform": "baijiahao" }),
        })
    }
}

struct BjhMockL3;

#[async_trait]
impl BjhDomDriver for BjhMockL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &BjhContentPayload,
    ) -> CoreResult<BjhPublishOutcome> {
        Ok(BjhPublishOutcome {
            item_id: Some("bjh_dom_1".into()),
            item_url: None,
            message: "bjh dom ok".into(),
            metadata: json!({}),
        })
    }
}

struct MpMockL2;

#[async_trait]
impl WechatMpProtocolTransport for MpMockL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_web_protocol(
        &self,
        _payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        Ok(WechatMpPublishOutcome {
            item_id: Some("mp_l2_e2e".into()),
            item_url: Some("https://mp.weixin.qq.com/s/e2e".into()),
            message: "wechat_mp L2 ok".into(),
            metadata: json!({ "channel": "l2_web_protocol" }),
        })
    }
}

struct MpMockL3;

#[async_trait]
impl WechatMpDomDriver for MpMockL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        Ok(WechatMpPublishOutcome {
            item_id: Some("mp_l3_e2e".into()),
            item_url: None,
            message: "wechat_mp L3 ok".into(),
            metadata: json!({}),
        })
    }
}

struct ChannelsMockL2;

#[async_trait]
impl ChannelsProtocolTransport for ChannelsMockL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_feed(
        &self,
        payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        Ok(ChannelsPublishOutcome {
            feed_id: Some("sph_e2e_1".into()),
            feed_url: Some("https://channels.weixin.qq.com/feed/e2e1".into()),
            message: format!("channels ok ({})", payload.kind.as_str()),
            metadata: json!({ "platform": "wechat_channels" }),
        })
    }
}

struct ChannelsMockL3;

#[async_trait]
impl ChannelsDomDriver for ChannelsMockL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        Ok(ChannelsPublishOutcome {
            feed_id: Some("sph_dom_1".into()),
            feed_url: None,
            message: "channels dom ok".into(),
            metadata: json!({}),
        })
    }
}

async fn spawn_mock_wechat_api() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/cgi-bin/token",
            get(|| async { Json(json!({ "access_token": "e2e_wx_tok", "expires_in": 7200 })) }),
        )
        .route(
            "/cgi-bin/material/add_material",
            post(|| async { Json(json!({ "media_id": "e2e_thumb_1" })) }),
        )
        .route(
            "/cgi-bin/draft/add",
            post(|Json(_b): Json<Value>| async { Json(json!({ "media_id": "e2e_draft_1" })) }),
        )
        .route(
            "/cgi-bin/freepublish/submit",
            post(|Json(_b): Json<Value>| async {
                Json(json!({ "errcode": 0, "errmsg": "ok", "publish_id": "e2e_pub_1" }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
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
async fn phase3_multiplatform_matrix_e2e() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempdir().unwrap();

    let (wx_base_url, wx_server) = spawn_mock_wechat_api().await;

    let storage: Arc<dyn Storage> =
        Arc::new(SqliteStorage::open(dir.path().join("p3.db")).unwrap());
    storage
        .upsert_tenant("t_p3", "Phase 3 Tenant")
        .await
        .unwrap();
    storage
        .create_api_key("t_p3", "sk-phase3-key", "e2e")
        .await
        .unwrap();

    let handle = spawn_control_plane(
        "127.0.0.1:0",
        Arc::clone(&storage),
        PluginRegistry::new(),
        "node-secret".into(),
        "t_p3".into(),
    )
    .await
    .unwrap();

    let node_data = dir.path().join("node_data");
    let cache = Arc::new(MediaCache::new(node_data.join("media_cache")).unwrap());
    let xhs_captcha = Arc::new(AtomicBool::new(false));

    let node_registry = PluginRegistry::new();
    node_registry
        .register_plugin(Arc::new(
            DouyinPlugin::new(node_data.clone(), Arc::new(DyMockFactory), cache.clone()).unwrap(),
        ))
        .unwrap();
    node_registry
        .register_plugin(Arc::new(
            XiaohongshuPlugin::new(
                node_data.clone(),
                cache.clone(),
                Arc::new(XhsMockL2 {
                    require_captcha: xhs_captcha.clone(),
                }),
                Arc::new(XhsMockL3),
            )
            .unwrap(),
        ))
        .unwrap();
    node_registry
        .register_plugin(Arc::new(
            BaijiahaoPlugin::new(
                node_data.clone(),
                cache.clone(),
                Arc::new(BjhMockL2),
                Arc::new(BjhMockL3),
            )
            .unwrap(),
        ))
        .unwrap();
    node_registry
        .register_plugin(Arc::new(
            WechatMpPlugin::new(
                node_data.clone(),
                cache.clone(),
                Some(WechatMpOfficialConfig {
                    app_id: Some("wx_id".into()),
                    app_secret: Some("wx_sec".into()),
                    access_token: None,
                    api_base_url: wx_base_url,
                }),
                Arc::new(MpMockL2),
                Arc::new(MpMockL3),
            )
            .unwrap(),
        ))
        .unwrap();
    node_registry
        .register_plugin(Arc::new(
            WechatChannelsPlugin::new(
                node_data.clone(),
                cache,
                Arc::new(ChannelsMockL2),
                Arc::new(ChannelsMockL3),
            )
            .unwrap(),
        ))
        .unwrap();

    let node_rt = NodeRuntime::with_registry(
        NodeConfig {
            server_ws_url: handle.ws_node_url.clone(),
            node_id: "node-matrix".into(),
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
    let node_bg = node_cancel.clone();
    let node_task = tokio::spawn(async move {
        node_rt.run_until_cancelled(node_bg).await;
    });

    for _ in 0..40 {
        if handle
            .state
            .hub
            .online_node_ids()
            .await
            .contains(&"node-matrix".to_string())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let transport_cfg = StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.clone())
        .auth_header("sk-phase3-key");
    let client = ().serve(StreamableHttpClientTransport::from_config(transport_cfg)).await.unwrap();

    // 1. Verify platform_list & plugin_list expose all 5 built-in platforms.
    let platforms_json = extract_json(
        &client
            .call_tool(CallToolRequestParams::new("platform_list"))
            .await
            .unwrap(),
    );
    let platform_ids: Vec<&str> = platforms_json["platforms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    for expected in [
        "douyin",
        "xiaohongshu",
        "baijiahao",
        "wechat_mp",
        "wechat_channels",
    ] {
        assert!(
            platform_ids.contains(&expected),
            "platform_list missing {expected}: {platform_ids:?}"
        );
    }

    let plugins_json = extract_json(
        &client
            .call_tool(CallToolRequestParams::new("plugin_list"))
            .await
            .unwrap(),
    );
    let plugin_ids: Vec<&str> = plugins_json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(plugin_ids.len(), 5);

    // Prepare media files.
    let video_file = dir.path().join("demo.mp4");
    let img_file = dir.path().join("demo.png");
    std::fs::write(&video_file, b"video-bytes").unwrap();
    std::fs::write(&img_file, b"image-bytes").unwrap();

    // 2. Video dispatch: douyin + xhs (alias) + sph (alias).
    for (platform, acct) in [("douyin", "dy_1"), ("xhs", "xhs_1"), ("sph", "sph_1")] {
        let res = extract_json(
            &client
                .call_tool(
                    CallToolRequestParams::new("content_publish").with_arguments(
                        json!({
                            "account_id": acct,
                            "platform": platform,
                            "kind": "video",
                            "title": "Matrix Video",
                            "media": [{ "type": "local_path", "path": video_file.to_string_lossy() }]
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    ),
                )
                .await
                .unwrap(),
        );
        assert!(
            res["task_id"].as_str().is_some(),
            "video dispatch failed on {platform}: {res}"
        );
    }

    // 3. ImageText dispatch: xiaohongshu + bjh (alias).
    for (platform, acct) in [("xiaohongshu", "xhs_2"), ("bjh", "bjh_1")] {
        let res = extract_json(
            &client
                .call_tool(
                    CallToolRequestParams::new("content_publish").with_arguments(
                        json!({
                            "account_id": acct,
                            "platform": platform,
                            "kind": "image_text",
                            "title": "Matrix ImageText",
                            "description": "hello",
                            "media": [{ "type": "local_path", "path": img_file.to_string_lossy() }]
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    ),
                )
                .await
                .unwrap(),
        );
        assert_eq!(res["result"]["status"], "succeeded");
    }

    // 4. Article dispatch: baijiahao + wechat_mp L1 official + wechat_mp L2 fallback.
    let bjh_art = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish").with_arguments(
                    json!({
                        "account_id": "bjh_2",
                        "platform": "baijiahao",
                        "kind": "article",
                        "title": "Matrix Article",
                        "description": "## Heading\n\nBody text.",
                        "media": [{ "type": "local_path", "path": img_file.to_string_lossy() }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(bjh_art["result"]["status"], "succeeded");

    let mp_l1 = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish").with_arguments(
                    json!({
                        "account_id": "mp_1",
                        "platform": "mp",
                        "kind": "article",
                        "title": "WeChat L1 Article",
                        "description": "## Intro\n\nOfficial **OpenAPI**.",
                        "media": [{ "type": "local_path", "path": img_file.to_string_lossy() }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(mp_l1["result"]["execution_tier"], "l1_official");
    assert_eq!(mp_l1["result"]["remote_item_id"], "e2e_pub_1");

    let mp_l2 = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish").with_arguments(
                    json!({
                        "account_id": "mp_2",
                        "platform": "wechat_mp",
                        "kind": "article",
                        "title": "WeChat L2 Article",
                        "description": "Body",
                        "preferred_tier": "l2_network_protocol"
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(mp_l2["result"]["execution_tier"], "l2_network_protocol");
    assert_eq!(mp_l2["result"]["remote_item_id"], "mp_l2_e2e");

    // 5. Intervention pause & resume end-to-end on Xiaohongshu.
    xhs_captcha.store(true, Ordering::SeqCst);
    let paused = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish").with_arguments(
                    json!({
                        "account_id": "xhs_cap",
                        "platform": "xiaohongshu",
                        "kind": "image_text",
                        "title": "Needs Human",
                        "media": [{ "type": "local_path", "path": img_file.to_string_lossy() }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    let cap_task_id = paused["task_id"].as_str().unwrap().to_string();
    assert_eq!(paused["result"]["status"], "needs_intervention");

    let status_before = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish_status").with_arguments(
                    json!({ "task_id": cap_task_id })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(
        status_before["status"],
        serde_json::to_value(PublishTaskStatus::NeedsIntervention).unwrap()
    );

    xhs_captcha.store(false, Ordering::SeqCst);
    let resumed = extract_json(
        &client
            .call_tool(
                CallToolRequestParams::new("content_publish_resume").with_arguments(
                    json!({ "task_id": cap_task_id })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap(),
    );
    assert_eq!(resumed["status"], "succeeded");

    let _ = client.cancel().await;
    node_cancel.cancel();
    let _ = node_task.await;
    handle.shutdown().await;
    wx_server.abort();
}
