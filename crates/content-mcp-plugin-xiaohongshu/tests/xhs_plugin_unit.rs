use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use content_mcp_core::{
    AuthSessionStatus, ContentKind, ContentPublishRequest, CoreError, CoreResult, ExecutionTier,
    MediaCache, MediaRef, PlatformPlugin, PublishMode, PublishTaskStatus, TierExecutor,
};
use content_mcp_plugin_xiaohongshu::{
    XhsDomDriver, XhsNotePayload, XhsProtocolTransport, XhsPublishOutcome, XhsSession,
    XiaohongshuPlugin,
};
use serde_json::json;
use tempfile::tempdir;

struct MockXhsL2 {
    logged_in: AtomicBool,
    unavailable: AtomicBool,
    require_captcha: AtomicBool,
}

#[async_trait]
impl XhsProtocolTransport for MockXhsL2 {
    async fn check_login(&self, _account_id: &str) -> CoreResult<bool> {
        Ok(self.logged_in.load(Ordering::SeqCst))
    }

    async fn upload_media(
        &self,
        _account_id: &str,
        kind: ContentKind,
        _path: &Path,
    ) -> CoreResult<String> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(CoreError::TierUnavailable("l2 offline".into()));
        }
        Ok(format!("xhs_media_{}", kind.as_str()))
    }

    async fn submit_note(
        &self,
        payload: &XhsNotePayload,
        uploaded_media_ids: &[String],
    ) -> CoreResult<XhsPublishOutcome> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(CoreError::TierUnavailable("l2 offline".into()));
        }
        if self.require_captcha.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "滑块验证码风控拦截，请人工完成验证".into(),
            ));
        }
        Ok(XhsPublishOutcome {
            note_id: Some("xhs_note_1001".into()),
            note_url: Some("https://www.xiaohongshu.com/explore/xhs_note_1001".into()),
            message: format!("published via L2 ({})", payload.kind.as_str()),
            metadata: json!({
                "uploaded_count": uploaded_media_ids.len(),
                "mode": format!("{:?}", payload.mode),
            }),
        })
    }
}

struct MockXhsL3 {
    require_sms: AtomicBool,
}

#[async_trait]
impl XhsDomDriver for MockXhsL3 {
    async fn check_login(&self, _account_id: &str, _profile_dir: &Path) -> CoreResult<bool> {
        Ok(true)
    }

    async fn publish_via_dom(
        &self,
        _profile_dir: &Path,
        payload: &XhsNotePayload,
    ) -> CoreResult<XhsPublishOutcome> {
        if self.require_sms.load(Ordering::SeqCst) {
            return Err(CoreError::InterventionRequired(
                "SMS verification required on creator.xiaohongshu.com".into(),
            ));
        }
        Ok(XhsPublishOutcome {
            note_id: Some("xhs_dom_2002".into()),
            note_url: Some("https://www.xiaohongshu.com/explore/xhs_dom_2002".into()),
            message: format!("published via L3 DOM ({})", payload.kind.as_str()),
            metadata: json!({ "fallback": "l3_dom" }),
        })
    }
}

fn sample_request(kind: ContentKind, path: PathBuf, mode: PublishMode) -> ContentPublishRequest {
    ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "xhs_acct_1".into(),
        platform: "xiaohongshu".into(),
        kind,
        title: "Test XHS note".into(),
        description: "Body content".into(),
        hashtags: vec!["rust".into(), "mcp".into()],
        media: vec![MediaRef::LocalPath {
            path,
            content_type: None,
        }],
        mode,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({}),
    }
}

#[tokio::test]
async fn xhs_cookie_sniff_and_profile_0700() {
    assert!(XhsSession::is_authenticated_cookie(
        "a1=x; web_session=abc123;"
    ));
    assert!(!XhsSession::is_authenticated_cookie("gid=12345;"));

    let dir = tempdir().unwrap();
    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockXhsL2 {
        logged_in: AtomicBool::new(false),
        unavailable: AtomicBool::new(false),
        require_captcha: AtomicBool::new(false),
    });
    let l3 = Arc::new(MockXhsL3 {
        require_sms: AtomicBool::new(false),
    });
    let plugin = XiaohongshuPlugin::new(dir.path().to_path_buf(), cache, l2.clone(), l3).unwrap();
    let profile = plugin.ensure_account_profile("acct_01").unwrap();
    assert!(profile.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    let auth = plugin
        .start_auth("t1", "acct_01", "node-1", "auth-1")
        .await
        .unwrap();
    assert_eq!(auth.status, AuthSessionStatus::Authenticated);
}

#[tokio::test]
async fn xhs_l2_publish_modes_and_l3_fallback() {
    let dir = tempdir().unwrap();
    let img = dir.path().join("note.png");
    let vid = dir.path().join("note.mp4");
    std::fs::write(&img, b"png-bytes").unwrap();
    std::fs::write(&vid, b"mp4-bytes").unwrap();

    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockXhsL2 {
        logged_in: AtomicBool::new(true),
        unavailable: AtomicBool::new(false),
        require_captcha: AtomicBool::new(false),
    });
    let l3 = Arc::new(MockXhsL3 {
        require_sms: AtomicBool::new(false),
    });
    let plugin = XiaohongshuPlugin::new(dir.path().to_path_buf(), cache, l2.clone(), l3).unwrap();

    // L2 ImageText immediate
    let r1 = TierExecutor::execute_publish(
        &plugin,
        "task-1",
        &sample_request(ContentKind::ImageText, img.clone(), PublishMode::PublishNow),
    )
    .await
    .unwrap();
    assert_eq!(r1.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(r1.result.status, PublishTaskStatus::Succeeded);

    // L2 Video draft & scheduled
    let r2 = TierExecutor::execute_publish(
        &plugin,
        "task-2",
        &sample_request(ContentKind::Video, vid.clone(), PublishMode::Draft),
    )
    .await
    .unwrap();
    assert_eq!(r2.result.status, PublishTaskStatus::Succeeded);

    let r3 = TierExecutor::execute_publish(
        &plugin,
        "task-3",
        &sample_request(
            ContentKind::ImageText,
            img.clone(),
            PublishMode::Scheduled {
                publish_at: Utc::now() + Duration::hours(2),
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(r3.result.status, PublishTaskStatus::Succeeded);

    // Simulate L2 unavailable -> automatic fallback to L3 DOM
    l2.unavailable.store(true, Ordering::SeqCst);
    let r4 = TierExecutor::execute_publish(
        &plugin,
        "task-4",
        &sample_request(ContentKind::Video, vid, PublishMode::PublishNow),
    )
    .await
    .unwrap();
    assert_eq!(r4.tier_used, ExecutionTier::L3BrowserDom);
    assert_eq!(r4.attempted_tiers.len(), 2);
    assert_eq!(r4.result.remote_item_id.as_deref(), Some("xhs_dom_2002"));
}

#[tokio::test]
async fn xhs_captcha_intervention_pauses_and_resumes_without_bypass() {
    let dir = tempdir().unwrap();
    let img = dir.path().join("note.png");
    std::fs::write(&img, b"png-bytes").unwrap();

    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockXhsL2 {
        logged_in: AtomicBool::new(true),
        unavailable: AtomicBool::new(false),
        require_captcha: AtomicBool::new(true),
    });
    let l3 = Arc::new(MockXhsL3 {
        require_sms: AtomicBool::new(false),
    });
    let plugin = XiaohongshuPlugin::new(dir.path().to_path_buf(), cache, l2.clone(), l3).unwrap();

    let outcome = TierExecutor::execute_publish(
        &plugin,
        "task-cap",
        &sample_request(ContentKind::ImageText, img, PublishMode::PublishNow),
    )
    .await
    .unwrap();
    // MUST stay on L2 and NOT fall back to L3
    assert_eq!(outcome.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(
        outcome.attempted_tiers,
        vec![ExecutionTier::L2NetworkProtocol]
    );
    assert_eq!(outcome.result.status, PublishTaskStatus::NeedsIntervention);
    assert_eq!(outcome.result.metadata["bypass_attempted"], json!(false));

    // Human completes captcha -> resume succeeds
    l2.require_captcha.store(false, Ordering::SeqCst);
    let resumed = plugin.resume_publish("task-cap").await.unwrap();
    assert_eq!(resumed.status, PublishTaskStatus::Succeeded);
    assert_eq!(resumed.remote_item_id.as_deref(), Some("xhs_note_1001"));
}

#[tokio::test]
async fn xhs_cancel_paused_task() {
    let dir = tempdir().unwrap();
    let img = dir.path().join("note.png");
    std::fs::write(&img, b"png-bytes").unwrap();

    let cache = Arc::new(MediaCache::new(dir.path().join("cache")).unwrap());
    let l2 = Arc::new(MockXhsL2 {
        logged_in: AtomicBool::new(true),
        unavailable: AtomicBool::new(false),
        require_captcha: AtomicBool::new(true),
    });
    let l3 = Arc::new(MockXhsL3 {
        require_sms: AtomicBool::new(false),
    });
    let plugin = XiaohongshuPlugin::new(dir.path().to_path_buf(), cache, l2, l3).unwrap();

    let outcome = TierExecutor::execute_publish(
        &plugin,
        "task-cancel",
        &sample_request(ContentKind::ImageText, img, PublishMode::PublishNow),
    )
    .await
    .unwrap();
    assert_eq!(outcome.result.status, PublishTaskStatus::NeedsIntervention);

    let cancelled = plugin.cancel_publish("task-cancel").await.unwrap();
    assert_eq!(cancelled.status, PublishTaskStatus::Cancelled);
}
