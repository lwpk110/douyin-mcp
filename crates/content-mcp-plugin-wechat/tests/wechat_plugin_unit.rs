use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    routing::{get, post},
    Json, Router,
};
use content_mcp_core::{
    ContentKind, ContentPublishRequest, CoreError, CoreResult, ExecutionTier, MediaCache, MediaRef,
    PlatformPlugin, PublishMode, PublishTaskStatus, TierExecutor,
};
use content_mcp_plugin_wechat::{
    markdown_to_wechat_html, ChannelsContentPayload, ChannelsDomDriver, ChannelsProtocolTransport,
    ChannelsPublishOutcome, WechatChannelsPlugin, WechatMpDomDriver, WechatMpOfficialConfig,
    WechatMpPayload, WechatMpPlugin, WechatMpProtocolTransport, WechatMpPublishOutcome,
};
use serde_json::{json, Value};
use tempfile::tempdir;

struct MockMpL2 {
    require_qr: AtomicBool,
}

#[async_trait]
impl WechatMpProtocolTransport for MockMpL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_web_protocol(
        &self,
        _payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        if self.require_qr.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "微信公众号发布需管理员扫码二次确认".into(),
            ));
        }
        Ok(WechatMpPublishOutcome {
            item_id: Some("mp_l2_777".into()),
            item_url: Some("https://mp.weixin.qq.com/s/mock777".into()),
            message: "published via L2 web protocol".into(),
            metadata: json!({ "channel": "l2_web_protocol" }),
        })
    }
}

struct MockMpL3;

#[async_trait]
impl WechatMpDomDriver for MockMpL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &WechatMpPayload,
    ) -> CoreResult<WechatMpPublishOutcome> {
        Ok(WechatMpPublishOutcome {
            item_id: Some("mp_dom_888".into()),
            item_url: None,
            message: "published via L3 DOM".into(),
            metadata: json!({ "channel": "l3_dom" }),
        })
    }
}

struct MockChannelsL2 {
    require_qr: AtomicBool,
}

#[async_trait]
impl ChannelsProtocolTransport for MockChannelsL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_feed(
        &self,
        payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        if self.require_qr.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "视频号发布风控确认，请扫码验证".into(),
            ));
        }
        Ok(ChannelsPublishOutcome {
            feed_id: Some("sph_feed_555".into()),
            feed_url: Some("https://channels.weixin.qq.com/feed/555".into()),
            message: format!("channels feed published ({})", payload.kind.as_str()),
            metadata: json!({ "platform": "wechat_channels" }),
        })
    }
}

struct MockChannelsL3;

#[async_trait]
impl ChannelsDomDriver for MockChannelsL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        _payload: &ChannelsContentPayload,
    ) -> CoreResult<ChannelsPublishOutcome> {
        Ok(ChannelsPublishOutcome {
            feed_id: Some("sph_dom_666".into()),
            feed_url: None,
            message: "channels published via L3".into(),
            metadata: json!({ "tier": "l3_dom" }),
        })
    }
}

async fn spawn_mock_wechat_api(uncertified_publish: bool) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/cgi-bin/token",
            get(|| async { Json(json!({ "access_token": "mock_wx_token", "expires_in": 7200 })) }),
        )
        .route(
            "/cgi-bin/material/add_material",
            post(|| async { Json(json!({ "media_id": "mock_thumb_media_1" })) }),
        )
        .route(
            "/cgi-bin/draft/add",
            post(|Json(_body): Json<Value>| async {
                Json(json!({ "media_id": "mock_draft_media_1" }))
            }),
        )
        .route(
            "/cgi-bin/freepublish/submit",
            post(move |Json(_body): Json<Value>| async move {
                if uncertified_publish {
                    Json(json!({ "errcode": 48001, "errmsg": "api unauthorized" }))
                } else {
                    Json(json!({ "errcode": 0, "errmsg": "ok", "publish_id": "mock_pub_12345" }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn wechat_markdown_typography_formatting() {
    let html =
        markdown_to_wechat_html("# Hello\n\n## Section\n\nA **bold** line.\n\n> Quote\n\n- item");
    assert!(html.contains("<section style="));
    assert!(html.contains("border-left:4px solid #07c160"));
    assert!(html.contains("<strong style=\"color:#111;\">bold</strong>"));
    assert!(html.contains("<blockquote"));
    assert!(html.contains("<li style=\"margin:6px 0;\">item</li>"));
}

#[tokio::test]
async fn wechat_mp_l1_official_openapi_end_to_end() {
    let (base_url, server) = spawn_mock_wechat_api(false).await;
    let dir = tempdir().unwrap();
    let cover = dir.path().join("cover.jpg");
    std::fs::write(&cover, b"fake-jpeg").unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());

    let plugin = WechatMpPlugin::new(
        dir.path().to_path_buf(),
        cache,
        Some(WechatMpOfficialConfig {
            app_id: Some("wx_app_1".into()),
            app_secret: Some("wx_secret_1".into()),
            access_token: None,
            api_base_url: base_url,
        }),
        Arc::new(MockMpL2 {
            require_qr: AtomicBool::new(false),
        }),
        Arc::new(MockMpL3),
    )
    .unwrap();

    let req = ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "mp_1".into(),
        platform: "wechat_mp".into(),
        kind: ContentKind::Article,
        title: "WeChat Official Article".into(),
        description: "## Intro\n\nPublished via **OpenAPI**.".into(),
        hashtags: vec![],
        media: vec![MediaRef::LocalPath {
            path: cover,
            content_type: Some("image/jpeg".into()),
        }],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({ "author": "Bot", "digest": "Summary" }),
    };

    let outcome = TierExecutor::execute_publish(&plugin, "mp-l1-1", &req)
        .await
        .unwrap();
    assert_eq!(outcome.tier_used, ExecutionTier::L1Official);
    assert_eq!(outcome.result.status, PublishTaskStatus::Succeeded);
    assert_eq!(
        outcome.result.remote_item_id.as_deref(),
        Some("mock_pub_12345")
    );
    assert_eq!(outcome.result.metadata["channel"], json!("l1_official"));

    server.abort();
}

#[tokio::test]
async fn wechat_mp_falls_back_to_l2_when_no_creds_or_uncertified() {
    let dir = tempdir().unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockMpL2 {
        require_qr: AtomicBool::new(false),
    });

    // Case 1: no official credentials -> fallback L1 -> L2
    let plugin_no_creds = WechatMpPlugin::new(
        dir.path().to_path_buf(),
        cache.clone(),
        None,
        l2.clone(),
        Arc::new(MockMpL3),
    )
    .unwrap();

    let req = ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "mp_2".into(),
        platform: "wechat_mp".into(),
        kind: ContentKind::Article,
        title: "Fallback Article".into(),
        description: "Body".into(),
        hashtags: vec![],
        media: vec![],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({}),
    };

    let r1 = TierExecutor::execute_publish(&plugin_no_creds, "mp-fb-1", &req)
        .await
        .unwrap();
    assert_eq!(r1.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(r1.result.remote_item_id.as_deref(), Some("mp_l2_777"));

    // Case 2: uncertified 48001 -> fallback L1 -> L2
    let (base_url, server) = spawn_mock_wechat_api(true).await;
    let plugin_uncert = WechatMpPlugin::new(
        dir.path().to_path_buf(),
        cache,
        Some(WechatMpOfficialConfig {
            app_id: None,
            app_secret: None,
            access_token: Some("pre_token".into()),
            api_base_url: base_url,
        }),
        l2.clone(),
        Arc::new(MockMpL3),
    )
    .unwrap();
    let r2 = TierExecutor::execute_publish(&plugin_uncert, "mp-fb-2", &req)
        .await
        .unwrap();
    assert_eq!(r2.tier_used, ExecutionTier::L2NetworkProtocol);

    // Secondary QR confirmation pauses task and resumes cleanly
    l2.require_qr.store(true, Ordering::SeqCst);
    let paused = TierExecutor::execute_publish(&plugin_no_creds, "mp-qr-1", &req)
        .await
        .unwrap();
    assert_eq!(paused.result.status, PublishTaskStatus::NeedsIntervention);
    l2.require_qr.store(false, Ordering::SeqCst);
    let resumed = plugin_no_creds.resume_publish("mp-qr-1").await.unwrap();
    assert_eq!(resumed.status, PublishTaskStatus::Succeeded);

    server.abort();
}

#[tokio::test]
async fn wechat_channels_publish_and_intervention_recovery() {
    let dir = tempdir().unwrap();
    let vid = dir.path().join("feed.mp4");
    std::fs::write(&vid, b"mp4-bytes").unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockChannelsL2 {
        require_qr: AtomicBool::new(true),
    });
    let plugin = WechatChannelsPlugin::new(
        dir.path().to_path_buf(),
        cache,
        l2.clone(),
        Arc::new(MockChannelsL3),
    )
    .unwrap();

    let req = ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "sph_1".into(),
        platform: "wechat_channels".into(),
        kind: ContentKind::Video,
        title: "Channels Short Video".into(),
        description: "Desc".into(),
        hashtags: vec!["sph".into()],
        media: vec![MediaRef::LocalPath {
            path: vid,
            content_type: Some("video/mp4".into()),
        }],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({}),
    };

    let paused = TierExecutor::execute_publish(&plugin, "sph-t1", &req)
        .await
        .unwrap();
    assert_eq!(paused.result.status, PublishTaskStatus::NeedsIntervention);

    l2.require_qr.store(false, Ordering::SeqCst);
    let resumed = plugin.resume_publish("sph-t1").await.unwrap();
    assert_eq!(resumed.status, PublishTaskStatus::Succeeded);
    assert_eq!(resumed.remote_item_id.as_deref(), Some("sph_feed_555"));
}
