use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use content_mcp_core::{
    ContentKind, ContentPublishRequest, CoreError, CoreResult, ExecutionTier, MediaCache, MediaRef,
    PlatformPlugin, PublishMode, PublishTaskStatus, TierExecutor,
};
use content_mcp_plugin_baijiahao::{
    normalize_article_html, BaijiahaoPlugin, BjhContentPayload, BjhDomDriver, BjhProtocolTransport,
    BjhPublishOutcome, BjhSession,
};
use serde_json::json;
use tempfile::tempdir;

struct MockBjhL2 {
    unavailable: AtomicBool,
    require_risk: AtomicBool,
    last_html: Mutex<String>,
}

#[async_trait]
impl BjhProtocolTransport for MockBjhL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(true)
    }

    async fn upload_media(
        &self,
        _account_id: &str,
        kind: ContentKind,
        _path: &Path,
    ) -> CoreResult<String> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(CoreError::TierUnavailable("bjh l2 down".into()));
        }
        Ok(format!("bjh_media_{}", kind.as_str()))
    }

    async fn submit_content(
        &self,
        payload: &BjhContentPayload,
        uploaded_media_ids: &[String],
    ) -> CoreResult<BjhPublishOutcome> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(CoreError::TierUnavailable("bjh l2 down".into()));
        }
        if self.require_risk.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "百家号触发安全验证，请人工完成验证".into(),
            ));
        }
        if let Ok(mut g) = self.last_html.lock() {
            *g = payload.body_html.clone();
        }
        Ok(BjhPublishOutcome {
            item_id: Some("bjh_art_9001".into()),
            item_url: Some("https://baijiahao.baidu.com/s?id=9001".into()),
            message: format!("bjh published ({})", payload.kind.as_str()),
            metadata: json!({
                "uploaded_media": uploaded_media_ids,
                "has_summary": payload.summary.is_some(),
            }),
        })
    }
}

struct MockBjhL3;

#[async_trait]
impl BjhDomDriver for MockBjhL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        payload: &BjhContentPayload,
    ) -> CoreResult<BjhPublishOutcome> {
        Ok(BjhPublishOutcome {
            item_id: Some("bjh_dom_3003".into()),
            item_url: Some("https://baijiahao.baidu.com/s?id=3003".into()),
            message: format!("bjh published via L3 ({})", payload.kind.as_str()),
            metadata: json!({ "tier": "l3_dom" }),
        })
    }
}

#[test]
fn article_markdown_normalization_and_session_sniff() {
    assert!(BjhSession::is_authenticated_cookie(
        "BDUSS=secret; STOKEN=1"
    ));
    assert!(!BjhSession::is_authenticated_cookie("BAIDUID=anon"));

    let md = "# Main Title\n\nIntro **bold** text.\n\n- point one\n- point two\n\n![cover](https://img.example/1.png)";
    let html = normalize_article_html(md);
    assert!(html.contains("<h1>Main Title</h1>"));
    assert!(html.contains("<p>Intro <strong>bold</strong> text.</p>"));
    assert!(html.contains("<ul>\n<li>point one</li>\n<li>point two</li>\n</ul>"));
    assert!(html.contains("<img src=\"https://img.example/1.png\" alt=\"cover\"/>"));

    let raw_html = "<p>Already HTML</p>";
    assert_eq!(normalize_article_html(raw_html), raw_html);
}

#[tokio::test]
async fn bjh_article_embedded_image_fallback_and_intervention() {
    let dir = tempdir().unwrap();
    let img = dir.path().join("embed.jpg");
    std::fs::write(&img, b"jpg-bytes").unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockBjhL2 {
        unavailable: AtomicBool::new(false),
        require_risk: AtomicBool::new(false),
        last_html: Mutex::new(String::new()),
    });
    let plugin = BaijiahaoPlugin::new(
        dir.path().to_path_buf(),
        cache,
        l2.clone(),
        Arc::new(MockBjhL3),
    )
    .unwrap();

    // Article publish on L2 with markdown normalization & embedded image
    let req = ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "bjh_1".into(),
        platform: "baijiahao".into(),
        kind: ContentKind::Article,
        title: "Rust Multi-platform Guide".into(),
        description: "## Overview\n\nFast and **safe**.".into(),
        hashtags: vec!["rust".into()],
        media: vec![MediaRef::LocalPath {
            path: img.clone(),
            content_type: Some("image/jpeg".into()),
        }],
        mode: PublishMode::Draft,
        cover_horizontal: Some(MediaRef::LocalPath {
            path: img.clone(),
            content_type: Some("image/jpeg".into()),
        }),
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({ "summary": "Short article digest" }),
    };

    let res = TierExecutor::execute_publish(&plugin, "bjh-t1", &req)
        .await
        .unwrap();
    assert_eq!(res.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(res.result.status, PublishTaskStatus::Succeeded);
    assert_eq!(res.result.metadata["has_summary"], json!(true));
    assert!(l2.last_html.lock().unwrap().contains("<h2>Overview</h2>"));

    // Fallback to L3 DOM when L2 unavailable
    l2.unavailable.store(true, Ordering::SeqCst);
    let fb = TierExecutor::execute_publish(&plugin, "bjh-t2", &req)
        .await
        .unwrap();
    assert_eq!(fb.tier_used, ExecutionTier::L3BrowserDom);
    assert_eq!(fb.result.remote_item_id.as_deref(), Some("bjh_dom_3003"));

    // Risk control intervention pauses without fallback, then resumes
    l2.unavailable.store(false, Ordering::SeqCst);
    l2.require_risk.store(true, Ordering::SeqCst);
    let paused = TierExecutor::execute_publish(&plugin, "bjh-t3", &req)
        .await
        .unwrap();
    assert_eq!(paused.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(paused.result.status, PublishTaskStatus::NeedsIntervention);

    l2.require_risk.store(false, Ordering::SeqCst);
    let resumed = plugin.resume_publish("bjh-t3").await.unwrap();
    assert_eq!(resumed.status, PublishTaskStatus::Succeeded);
}
