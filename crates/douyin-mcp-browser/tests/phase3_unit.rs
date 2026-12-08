use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use douyin_mcp_browser::{
    derive_idempotency_key, AccountId, BrowserDriver, BrowserDriverFactory, BrowserError,
    BrowserResult, JobStore, MockBrowserDriver, MockPageState, PostPublishReadback,
    PostPublishReadbackProvider, PublishJobManager, PublishJobRecord, PublishJobState,
    PublishRequest, PublishStage, PublishVisibility, PublisherConfig, CREATOR_MANAGE_URL,
    CREATOR_UPLOAD_URL, UPLOAD_INPUT_SELECTOR,
};
use tempfile::TempDir;

fn create_dummy_video(dir: &TempDir, name: &str, content: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, content).unwrap();
    path
}

fn sample_request(video_path: PathBuf) -> PublishRequest {
    PublishRequest {
        account_id: AccountId::new("creator_phase3").unwrap(),
        video_path,
        title: "Phase 3 异步发布状态机测试".to_string(),
        caption: "异步任务、幂等防重与断点恢复测试文案".to_string(),
        hashtags: vec!["Rust".to_string(), "#自动化发布".to_string()],
        visibility: Some(PublishVisibility::Public),
        idempotency_key: None,
    }
}

fn build_happy_path_driver(title: &str) -> MockBrowserDriver {
    let state_upload = MockPageState::new(CREATOR_UPLOAD_URL, "上传视频 点击上传")
        .with_selector(UPLOAD_INPUT_SELECTOR);

    let state_editor = MockPageState::new(
        CREATOR_UPLOAD_URL,
        "作品标题 添加作品简介 发文助手 作品未见异常 封面检测通过 发布",
    )
    .with_semantic_at("textbox", "填写作品标题", "input:title", 400.0, 200.0)
    .with_semantic_at("textbox", "添加作品简介", "input:caption", 400.0, 320.0)
    .with_semantic_at("option", "#Rust", "opt:hashtag", 420.0, 360.0)
    .with_semantic_at("button", "发布", "btn:publish", 720.0, 820.0);

    let state_manage = MockPageState::new(CREATOR_MANAGE_URL, format!("作品管理 发布成功 {title}"));

    let driver = MockBrowserDriver::with_state(state_upload);
    driver.on_upload_transition(state_editor);
    driver.on_click_transition("btn:publish", state_manage);
    driver
}

struct QueuedDriverFactory {
    drivers: Mutex<VecDeque<MockBrowserDriver>>,
    created_count: Arc<AtomicUsize>,
}

impl QueuedDriverFactory {
    fn new(drivers: Vec<MockBrowserDriver>) -> (Self, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        (
            Self {
                drivers: Mutex::new(drivers.into()),
                created_count: Arc::clone(&count),
            },
            count,
        )
    }
}

#[async_trait]
impl BrowserDriverFactory for QueuedDriverFactory {
    async fn create_driver(
        &self,
        _account_id: &AccountId,
        _profile_dir: &Path,
        _cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>> {
        self.created_count.fetch_add(1, Ordering::SeqCst);
        let driver = self
            .drivers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| BrowserError::LaunchFailed("no mock driver queued".to_string()))?;
        Ok(Box::new(driver))
    }
}

struct StubReadbackProvider;

#[async_trait]
impl PostPublishReadbackProvider for StubReadbackProvider {
    async fn readback(&self, request: &PublishRequest) -> PostPublishReadback {
        PostPublishReadback {
            status: "matched".to_string(),
            checked_at: Utc::now().to_rfc3339(),
            aweme_id: Some("7400000000000009999".to_string()),
            desc: Some(request.title.clone()),
            share_url: Some("https://www.douyin.com/video/7400000000000009999".to_string()),
            message: Some("matched via mock open-cli video list".to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// 1. All 10 state transitions, illegal transition rejection & persistence reload
// ---------------------------------------------------------------------------

#[test]
fn state_machine_enforces_all_10_states_and_rejects_illegal_transitions() {
    assert_eq!(PublishJobState::ALL.len(), 10);

    // Legal full happy path including Checking -> Checking self-loop.
    let tmp = TempDir::new().unwrap();
    let video = create_dummy_video(&tmp, "demo.mp4", b"video-bytes");
    let req = sample_request(video);
    let key = derive_idempotency_key(&req).unwrap();
    let mut rec = PublishJobRecord::new_pending(req, key, None);

    assert_eq!(rec.state, PublishJobState::Pending);
    rec.transition_to(PublishJobState::AwaitingAuth, "auth check")
        .unwrap();
    rec.transition_to(PublishJobState::Uploading, "logged in")
        .unwrap();
    rec.transition_to(PublishJobState::Editing, "upload ready")
        .unwrap();
    rec.transition_to(PublishJobState::Checking, "metadata filled")
        .unwrap();
    rec.transition_to(PublishJobState::Checking, "cover remediated & rechecked")
        .unwrap();
    rec.transition_to(PublishJobState::Publishing, "assistant passed")
        .unwrap();
    // Publishing CANNOT be cancelled!
    let err = rec
        .transition_to(PublishJobState::Cancelled, "attempt cancel in publishing")
        .unwrap_err();
    assert!(matches!(err, BrowserError::InvalidStateTransition { .. }));
    assert!(!PublishJobState::Publishing.is_cancellable());

    rec.transition_to(PublishJobState::Published, "redirected to manage")
        .unwrap();
    assert!(rec.state.is_terminal());
    assert!(!rec.state.is_cancellable());
    assert_eq!(rec.state_history.len(), 7);

    // Terminal states reject ALL outgoing transitions.
    for terminal in [
        PublishJobState::Published,
        PublishJobState::Failed,
        PublishJobState::Cancelled,
    ] {
        for next in PublishJobState::ALL {
            assert!(
                !terminal.can_transition_to(next),
                "terminal state {terminal} must not transition to {next}"
            );
        }
    }

    // Illegal jumps rejected.
    assert!(!PublishJobState::Pending.can_transition_to(PublishJobState::Published));
    assert!(!PublishJobState::Pending.can_transition_to(PublishJobState::Publishing));
    assert!(!PublishJobState::Uploading.can_transition_to(PublishJobState::Published));
    assert!(!PublishJobState::Editing.can_transition_to(PublishJobState::Publishing));

    // NeedsIntervention recovery edges legal.
    for target in [
        PublishJobState::AwaitingAuth,
        PublishJobState::Uploading,
        PublishJobState::Editing,
        PublishJobState::Checking,
        PublishJobState::Publishing,
        PublishJobState::Published,
        PublishJobState::Cancelled,
        PublishJobState::Failed,
    ] {
        assert!(
            PublishJobState::NeedsIntervention.can_transition_to(target),
            "needs_intervention should allow transition to {target}"
        );
    }
}

#[test]
fn job_store_persists_atomically_reloads_across_restarts_and_sanitizes_secrets() {
    let tmp = TempDir::new().unwrap();
    let video = create_dummy_video(&tmp, "persist.mp4", b"persist-video-content");
    let req = sample_request(video);
    let key = derive_idempotency_key(&req).unwrap();

    let job_id = {
        let store = JobStore::open(tmp.path()).unwrap();
        let mut rec = PublishJobRecord::new_pending(req.clone(), key.clone(), None);
        rec.error = Some("cookie: secret_val_123 phone 13812345678".to_string());
        rec.manage_url =
            Some("https://creator.douyin.com/creator-micro/content/manage?token=abc".to_string());
        let (created, dedup) = store.create_or_deduplicate(rec).unwrap();
        assert!(!dedup);
        created.job_id
    };

    // Reload from a brand-new JobStore instance (simulating process restart).
    let reloaded_store = JobStore::open(tmp.path()).unwrap();
    let loaded = reloaded_store.load(&job_id).unwrap();
    assert_eq!(loaded.job_id, job_id);
    assert_eq!(loaded.idempotency_key, key);
    assert_eq!(loaded.state, PublishJobState::Pending);

    // Verify sanitization prevented credential leakage into job JSON.
    let raw_json = fs::read_to_string(reloaded_store.job_path(&job_id).unwrap()).unwrap();
    assert!(!raw_json.contains("secret_val_123"));
    assert!(!raw_json.contains("13812345678"));
    assert!(!raw_json.contains("token=abc"));

    // Verify 0700 directory & 0600 file permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(reloaded_store.jobs_dir())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "jobs dir must be 0700");

        let file_mode = fs::metadata(reloaded_store.job_path(&job_id).unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "job JSON file must be 0600");
    }
}

// ---------------------------------------------------------------------------
// 2. Idempotency key derivation & deduplication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn idempotency_key_deduplicates_identical_submits_and_separates_distinct_intents() {
    let tmp = TempDir::new().unwrap();
    let video_a = create_dummy_video(&tmp, "a.mp4", b"video-payload-a");
    let video_b = create_dummy_video(&tmp, "b.mp4", b"video-payload-b");

    let req1 = sample_request(video_a.clone());
    let mut req1_normalized_same = req1.clone();
    req1_normalized_same.title = format!("  {}  ", req1.title);
    req1_normalized_same.hashtags = vec!["#Rust".to_string(), "自动化发布".to_string()];

    let mut req2_diff_title = req1.clone();
    req2_diff_title.title = "完全不同的视频标题".to_string();

    let req3_diff_video = sample_request(video_b);

    assert_eq!(
        derive_idempotency_key(&req1).unwrap(),
        derive_idempotency_key(&req1_normalized_same).unwrap(),
        "normalized identical intents must derive the same idempotency_key"
    );
    assert_ne!(
        derive_idempotency_key(&req1).unwrap(),
        derive_idempotency_key(&req2_diff_title).unwrap(),
        "distinct title must derive a distinct idempotency_key"
    );
    assert_ne!(
        derive_idempotency_key(&req1).unwrap(),
        derive_idempotency_key(&req3_diff_video).unwrap(),
        "distinct video bytes must derive a distinct idempotency_key"
    );

    let (factory, created_count) = QueuedDriverFactory::new(vec![
        build_happy_path_driver(&req1.title),
        build_happy_path_driver(&req2_diff_title.title),
    ]);
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        None,
    )
    .unwrap();

    let first = manager.submit_job(req1.clone(), None).await.unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.state, PublishJobState::Pending);

    // Wait until published.
    let settled = manager
        .wait_for_settled(&first.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(settled.state, PublishJobState::Published);

    // Re-submit identical request -> MUST return existing published job_id without spawning new driver!
    let duplicate = manager
        .submit_job(req1_normalized_same, None)
        .await
        .unwrap();
    assert!(duplicate.deduplicated);
    assert_eq!(duplicate.job_id, first.job_id);
    assert_eq!(duplicate.state, PublishJobState::Published);
    assert_eq!(
        created_count.load(Ordering::SeqCst),
        1,
        "duplicate submit must NOT spawn another browser driver"
    );

    // Distinct intent -> creates a new job.
    let second = manager.submit_job(req2_diff_title, None).await.unwrap();
    assert!(!second.deduplicated);
    assert_ne!(second.job_id, first.job_id);
    let settled2 = manager
        .wait_for_settled(&second.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(settled2.state, PublishJobState::Published);
    assert_eq!(created_count.load(Ordering::SeqCst), 2);
}

// ---------------------------------------------------------------------------
// 3. End-to-end async lifecycle + non-blocking post-publish readback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn async_submit_runs_in_background_and_attaches_non_blocking_readback() {
    let tmp = TempDir::new().unwrap();
    let video = create_dummy_video(&tmp, "e2e.mp4", b"e2e-video-bytes");
    let req = sample_request(video);

    let (factory, _) = QueuedDriverFactory::new(vec![build_happy_path_driver(&req.title)]);
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        Some(Arc::new(StubReadbackProvider)),
    )
    .unwrap();

    let submitted = manager.submit_job(req, None).await.unwrap();
    assert_eq!(submitted.state, PublishJobState::Pending);

    let settled = manager
        .wait_for_settled(&submitted.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(settled.state, PublishJobState::Published);
    assert_eq!(settled.manage_url.as_deref(), Some(CREATOR_MANAGE_URL));
    assert_eq!(settled.verified_via_manage_page, Some(true));

    // Wait briefly for detached non-blocking readback task to attach.
    let mut final_rec = settled;
    for _ in 0..40 {
        if final_rec.readback.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        final_rec = manager.get_status(&submitted.job_id).await.unwrap();
    }
    let rb = final_rec.readback.expect("expected readback attached");
    assert_eq!(rb.status, "matched");
    assert_eq!(rb.aweme_id.as_deref(), Some("7400000000000009999"));

    // Verify persisted state history contains full progression.
    let states: Vec<PublishJobState> = final_rec.state_history.iter().map(|s| s.to).collect();
    assert!(states.contains(&PublishJobState::AwaitingAuth));
    assert!(states.contains(&PublishJobState::Uploading));
    assert!(states.contains(&PublishJobState::Editing));
    assert!(states.contains(&PublishJobState::Checking));
    assert!(states.contains(&PublishJobState::Publishing));
    assert_eq!(states.last(), Some(&PublishJobState::Published));
}

// ---------------------------------------------------------------------------
// 4. needs_intervention -> resume_job -> published (both normal & uncertain post-publish)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn needs_intervention_resume_reaches_published_and_uncertain_post_publish_never_double_clicks(
) {
    let tmp = TempDir::new().unwrap();
    let video = create_dummy_video(&tmp, "resume.mp4", b"resume-video-bytes");
    let req = sample_request(video);

    // Case A: First attempt hits risk-control during Checking -> NeedsIntervention.
    // Second attempt (after user resolves) succeeds -> Published.
    let driver_risk = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR),
    );
    driver_risk.on_upload_transition(
        MockPageState::new(
            CREATOR_UPLOAD_URL,
            "作品标题 添加作品简介 安全验证 滑块验证",
        )
        .with_semantic_at("textbox", "填写作品标题", "input:title", 400.0, 200.0)
        .with_semantic_at("textbox", "添加作品简介", "input:caption", 400.0, 320.0),
    );

    let driver_resume_ok = build_happy_path_driver(&req.title);
    let (factory, _) = QueuedDriverFactory::new(vec![driver_risk, driver_resume_ok]);
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        None,
    )
    .unwrap();

    let job = manager.submit_job(req.clone(), None).await.unwrap();
    let paused = manager
        .wait_for_settled(&job.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(paused.state, PublishJobState::NeedsIntervention);
    assert!(paused.intervention_guidance.is_some());
    assert!(paused.diagnostics.is_some());

    let resumed = manager.resume_job(&job.job_id).await.unwrap();
    assert_eq!(resumed.state, PublishJobState::AwaitingAuth);

    let finished = manager
        .wait_for_settled(&job.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(finished.state, PublishJobState::Published);

    // Case B: Uncertain post-publish state (last_stage = Verifying).
    // Resuming MUST verify /creator-micro/content/manage ONLY and NEVER click Publish again!
    let tmp2 = TempDir::new().unwrap();
    let video2 = create_dummy_video(&tmp2, "uncertain.mp4", b"uncertain-video-bytes");
    let mut req2 = sample_request(video2);
    req2.title = "不确定发布回查测试".to_string();

    // Driver 1 clicks publish, stays on upload page (no redirect), and manage page doesn't show it yet.
    let driver_uncertain = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR),
    );
    driver_uncertain.on_upload_transition(
        MockPageState::new(
            CREATOR_UPLOAD_URL,
            "作品标题 添加作品简介 发文助手 作品未见异常 封面检测通过 发布",
        )
        .with_semantic_at("textbox", "填写作品标题", "input:title", 400.0, 200.0)
        .with_semantic_at("textbox", "添加作品简介", "input:caption", 400.0, 320.0)
        .with_semantic_at("option", "#Rust", "opt:hashtag", 420.0, 360.0)
        .with_semantic_at("button", "发布", "btn:publish", 720.0, 820.0),
    );
    // Note: no transition on btn:publish -> triggers post-publish timeout -> goto manage_url -> empty manage page.

    // Driver 2 (for resume): manage page now contains the published video title!
    let driver_verify_only = MockBrowserDriver::with_state(MockPageState::new(
        CREATOR_MANAGE_URL,
        format!("作品管理 {}", req2.title),
    ));

    let (factory2, _) = QueuedDriverFactory::new(vec![driver_uncertain, driver_verify_only]);
    let manager2 = PublishJobManager::new(
        tmp2.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory2),
        None,
    )
    .unwrap();

    let job2 = manager2.submit_job(req2, None).await.unwrap();
    let paused2 = manager2
        .wait_for_settled(&job2.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(paused2.state, PublishJobState::NeedsIntervention);
    assert_eq!(paused2.last_stage, Some(PublishStage::Verifying));
    assert!(paused2.is_uncertain_post_publish());

    let resumed2 = manager2.resume_job(&job2.job_id).await.unwrap();
    assert_eq!(resumed2.state, PublishJobState::Publishing);

    let finished2 = manager2
        .wait_for_settled(&job2.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(finished2.state, PublishJobState::Published);
    assert_eq!(finished2.verified_via_manage_page, Some(true));
}

// ---------------------------------------------------------------------------
// 5. cancel_job succeeds in cancellable states & is refused in publishing / published
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_job_succeeds_in_cancellable_states_and_refuses_publishing_and_published() {
    let tmp = TempDir::new().unwrap();
    let video = create_dummy_video(&tmp, "cancel.mp4", b"cancel-video-bytes");
    let req = sample_request(video);

    let (factory, _) = QueuedDriverFactory::new(vec![]);
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        None,
    )
    .unwrap();

    // Test cancelling in every cancellable state directly via persisted records.
    for cancellable_state in [
        PublishJobState::Pending,
        PublishJobState::AwaitingAuth,
        PublishJobState::Uploading,
        PublishJobState::Editing,
        PublishJobState::Checking,
        PublishJobState::NeedsIntervention,
    ] {
        let mut rec = PublishJobRecord::new_pending(
            req.clone(),
            format!("idem-cancel-{}", cancellable_state.as_str()),
            None,
        );
        rec.state = cancellable_state;
        manager.store().save(&rec).unwrap();

        let cancelled = manager.cancel_job(&rec.job_id).await.unwrap();
        assert_eq!(cancelled.state, PublishJobState::Cancelled);
    }

    // Test refusal in non-cancellable states: Publishing, Published, Failed, Cancelled.
    for blocked_state in [
        PublishJobState::Publishing,
        PublishJobState::Published,
        PublishJobState::Failed,
        PublishJobState::Cancelled,
    ] {
        let mut rec = PublishJobRecord::new_pending(
            req.clone(),
            format!("idem-nocancel-{}", blocked_state.as_str()),
            None,
        );
        rec.state = blocked_state;
        manager.store().save(&rec).unwrap();

        let err = manager.cancel_job(&rec.job_id).await.unwrap_err();
        assert!(
            matches!(err, BrowserError::InvalidJobOperation(_)),
            "expected InvalidJobOperation when cancelling state {blocked_state}, got {err:?}"
        );
    }
}
