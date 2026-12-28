use std::sync::Arc;

use content_mcp_core::{
    AuthSessionStatus, ContentKind, ContentPublishRequest, ExecutionTier, MediaCache,
    PlatformPlugin, PublishMode, TierExecutor,
};
use content_mcp_plugin_douyin::DouyinPlugin;
use douyin_mcp_browser::{
    BrowserDriver, BrowserDriverFactory, BrowserResult, MockBrowserDriver, MockPageState,
    ProfileManager, CREATOR_UPLOAD_URL,
};
use serde_json::json;
use tempfile::tempdir;

struct TestMockFactory;

#[async_trait::async_trait]
impl BrowserDriverFactory for TestMockFactory {
    async fn create_driver(
        &self,
        _account_id: &douyin_mcp_browser::AccountId,
        _profile_dir: &std::path::Path,
        _cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>> {
        Ok(Box::new(MockBrowserDriver::with_state(MockPageState::new(
            CREATOR_UPLOAD_URL,
            "上传视频",
        ))))
    }
}

#[tokio::test]
async fn douyin_plugin_auth_profile_and_l1_to_l3_fallback() {
    let dir = tempdir().unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("media")).unwrap());
    let plugin =
        DouyinPlugin::new(dir.path().to_path_buf(), Arc::new(TestMockFactory), cache).unwrap();

    let session = plugin
        .start_auth("tenant_a", "dy_acct_1", "node-1", "auth-123")
        .await
        .unwrap();
    assert_eq!(session.status, AuthSessionStatus::AwaitingUserAction);
    assert!(ProfileManager::new(dir.path())
        .profile_dir(&douyin_mcp_browser::AccountId::new("dy_acct_1").unwrap())
        .exists());

    let loaded = plugin.auth_status("auth-123").await.unwrap();
    assert_eq!(loaded.auth_session_id, "auth-123");

    let video_path = dir.path().join("clip.mp4");
    std::fs::write(&video_path, b"fake-mp4-content").unwrap();

    let req = ContentPublishRequest {
        tenant_id: "tenant_a".into(),
        account_id: "dy_acct_1".into(),
        platform: "douyin".into(),
        kind: ContentKind::Video,
        title: "Test video".into(),
        description: "Desc".into(),
        hashtags: vec!["demo".into()],
        media: vec![content_mcp_core::MediaRef::LocalPath {
            path: video_path,
            content_type: Some("video/mp4".into()),
        }],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: Some("idem-dy-1".into()),
        preferred_tier: None,
        extra: json!({}),
    };

    // TierExecutor tries L1 (read-only/unsupported) and automatically falls back to L3.
    let outcome = TierExecutor::execute_publish(&plugin, "task-dy-1", &req)
        .await
        .unwrap();
    assert_eq!(outcome.tier_used, ExecutionTier::L3BrowserDom);
    assert_eq!(
        outcome.attempted_tiers,
        vec![ExecutionTier::L1Official, ExecutionTier::L3BrowserDom]
    );
    assert!(outcome.result.metadata.get("douyin_job_id").is_some());

    let caps = plugin
        .call_custom_tool("douyin_plugin_capabilities", json!({}))
        .await
        .unwrap();
    assert_eq!(caps["platform"], "douyin");
}
