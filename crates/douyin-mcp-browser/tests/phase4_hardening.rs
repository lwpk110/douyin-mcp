use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use douyin_mcp_browser::{
    capture_diagnostic_bundle, chrome_binary_names_for, chrome_candidate_paths_for,
    derive_idempotency_key, discover_chrome_binary_with_lookup, sanitize_cdp_endpoint,
    sanitize_diagnostic_text, validate_cdp_endpoint, AccountId, BrowserDriver,
    BrowserDriverFactory, BrowserError, BrowserResult, CdpBrowserDriver, CdpConfig, HostPlatform,
    JobStore, MockBrowserDriver, MockPageState, ProfileManager, PublishJobManager,
    PublishJobRecord, PublishJobState, PublishRequest, PublishStage, PublishVisibility,
    PublisherConfig, StepTraceEntry, CREATOR_MANAGE_URL, CREATOR_UPLOAD_URL, ENV_CHROME_BIN,
    ENV_CHROME_PATH, ENV_CHROME_PATH_FALLBACK, UPLOAD_INPUT_SELECTOR,
};
use tempfile::TempDir;
use tokio::sync::Barrier;

fn create_dummy_video(dir: &TempDir, name: &str, content: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, content).unwrap();
    path
}

fn sample_request(account: &str, video_path: PathBuf, title: &str) -> PublishRequest {
    PublishRequest {
        account_id: AccountId::new(account).unwrap(),
        video_path,
        title: title.to_string(),
        caption: "Phase 4 崩溃恢复与并发稳定性测试".to_string(),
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

// ---------------------------------------------------------------------------
// 1. Process Restart Durability: History, Idempotency & Resume Across Restart
// ---------------------------------------------------------------------------

#[tokio::test]
async fn manager_restart_preserves_history_idempotency_and_resumes_needs_intervention() {
    let tmp = TempDir::new().unwrap();
    let video_done = create_dummy_video(&tmp, "done.mp4", b"done-video-bytes");
    let video_paused = create_dummy_video(&tmp, "paused.mp4", b"paused-video-bytes");

    let req_done = sample_request("acct_restart", video_done, "重启前已完成发布");
    let req_paused = sample_request("acct_restart", video_paused, "重启前暂停待恢复");

    // Process 1: Publish one job to completion and pause a second job in NeedsIntervention.
    let (done_job_id, paused_job_id, done_history_len) = {
        let driver_ok = build_happy_path_driver(&req_done.title);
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

        let (factory, _) = QueuedDriverFactory::new(vec![driver_ok, driver_risk]);
        let manager = PublishJobManager::new(
            tmp.path(),
            PublisherConfig::deterministic_fast(),
            Arc::new(factory),
            None,
        )
        .unwrap();

        let job1 = manager.submit_job(req_done.clone(), None).await.unwrap();
        let settled1 = manager
            .wait_for_settled(&job1.job_id, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(settled1.state, PublishJobState::Published);

        let job2 = manager.submit_job(req_paused.clone(), None).await.unwrap();
        let settled2 = manager
            .wait_for_settled(&job2.job_id, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(settled2.state, PublishJobState::NeedsIntervention);

        (job1.job_id, job2.job_id, settled1.state_history.len())
    };
    // Process 1 dropped here — simulating full process restart.

    // Process 2: Recreate PublishJobManager against the exact same data_dir.
    let (factory2, created_count2) =
        QueuedDriverFactory::new(vec![build_happy_path_driver(&req_paused.title)]);
    let manager2 = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory2),
        None,
    )
    .unwrap();

    // Job 1 history and state must be intact.
    let reloaded1 = manager2.get_status(&done_job_id).await.unwrap();
    assert_eq!(reloaded1.state, PublishJobState::Published);
    assert_eq!(reloaded1.state_history.len(), done_history_len);
    assert_eq!(reloaded1.manage_url.as_deref(), Some(CREATOR_MANAGE_URL));

    // Resubmitting Job 1 after restart must deduplicate without spawning a driver!
    let dedup = manager2.submit_job(req_done, None).await.unwrap();
    assert!(dedup.deduplicated);
    assert_eq!(dedup.job_id, done_job_id);
    assert_eq!(created_count2.load(Ordering::SeqCst), 0);

    // Job 2 remains in NeedsIntervention and resumes cleanly to Published after restart.
    let reloaded2 = manager2.get_status(&paused_job_id).await.unwrap();
    assert_eq!(reloaded2.state, PublishJobState::NeedsIntervention);

    let resumed = manager2.resume_job(&paused_job_id).await.unwrap();
    assert_eq!(resumed.state, PublishJobState::AwaitingAuth);

    let settled2 = manager2
        .wait_for_settled(&paused_job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(settled2.state, PublishJobState::Published);
    assert_eq!(created_count2.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// 2. Crash Recovery of Stale In-Flight Jobs (Especially `publishing`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn crash_recovery_transitions_stale_inflight_jobs_and_protects_publishing_from_double_click()
{
    let tmp = TempDir::new().unwrap();
    let store = JobStore::open(tmp.path()).unwrap();

    // Simulate a sudden crash leaving jobs stuck in uploading, editing, checking, and publishing.
    let mut crashed_ids: HashMap<PublishJobState, String> = HashMap::new();
    for (idx, state) in [
        PublishJobState::Pending,
        PublishJobState::AwaitingAuth,
        PublishJobState::Uploading,
        PublishJobState::Editing,
        PublishJobState::Checking,
        PublishJobState::Publishing,
    ]
    .into_iter()
    .enumerate()
    {
        let video = create_dummy_video(
            &tmp,
            &format!("crashed_{idx}.mp4"),
            format!("crashed-payload-{idx}").as_bytes(),
        );
        let req = sample_request(
            "acct_crash",
            video,
            &format!("崩溃恢复任务_{}", state.as_str()),
        );
        let key = derive_idempotency_key(&req).unwrap();
        let mut rec = PublishJobRecord::new_pending(req, key, None);
        rec.state = state;
        if state == PublishJobState::Uploading {
            rec.last_stage = Some(PublishStage::Uploading);
        }
        let (created, _) = store.create_or_deduplicate(rec).unwrap();
        crashed_ids.insert(state, created.job_id);
    }

    // Prepare drivers for resuming:
    // 1. For the crashed `publishing` job: manage page already shows the published video.
    //    Driver has NO publish button; resuming MUST verify manage page only and NEVER click Publish.
    let driver_verify_only = MockBrowserDriver::with_state(MockPageState::new(
        CREATOR_MANAGE_URL,
        "作品管理 崩溃恢复任务_publishing",
    ));
    // 2. For the crashed `uploading` job: normal full retry succeeds.
    let driver_retry_upload = build_happy_path_driver("崩溃恢复任务_uploading");

    let (factory, _) = QueuedDriverFactory::new(vec![driver_verify_only, driver_retry_upload]);

    // Recreate PublishJobManager — automatic crash recovery runs on startup.
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        None,
    )
    .unwrap();

    // Every stale in-flight job must now be safely in NeedsIntervention.
    for (orig_state, job_id) in &crashed_ids {
        let rec = manager.get_status(job_id).await.unwrap();
        assert_eq!(
            rec.state,
            PublishJobState::NeedsIntervention,
            "job crashed in {orig_state} must recover to needs_intervention"
        );
        assert!(
            rec.intervention_guidance.is_some(),
            "recovered job from {orig_state} must include guidance"
        );
    }

    // Specifically verify the crashed `publishing` job has anti-duplicate guidance & uncertain flag.
    let pub_job_id = &crashed_ids[&PublishJobState::Publishing];
    let pub_rec = manager.get_status(pub_job_id).await.unwrap();
    assert!(
        pub_rec.is_uncertain_post_publish(),
        "job crashed in publishing must be flagged as uncertain post-publish"
    );
    let guidance = pub_rec.intervention_guidance.as_deref().unwrap_or("");
    assert!(
        guidance.contains("/creator-micro/content/manage"),
        "anti-duplicate guidance must reference manage page: {guidance}"
    );
    assert!(
        guidance.contains("NOT double-click Publish"),
        "anti-duplicate guidance must explicitly warn against double-clicking Publish: {guidance}"
    );

    // Resuming the crashed `publishing` job verifies manage page ONLY -> Published!
    let resumed_pub = manager.resume_job(pub_job_id).await.unwrap();
    assert_eq!(resumed_pub.state, PublishJobState::Publishing);
    let finished_pub = manager
        .wait_for_settled(pub_job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(finished_pub.state, PublishJobState::Published);
    assert_eq!(finished_pub.verified_via_manage_page, Some(true));

    // Resuming the crashed `uploading` job retries cleanly -> Published!
    let upload_job_id = &crashed_ids[&PublishJobState::Uploading];
    let resumed_up = manager.resume_job(upload_job_id).await.unwrap();
    assert_eq!(resumed_up.state, PublishJobState::AwaitingAuth);
    let finished_up = manager
        .wait_for_settled(upload_job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(finished_up.state, PublishJobState::Published);

    // Cancelling the crashed `editing` job succeeds cleanly -> Cancelled!
    let edit_job_id = &crashed_ids[&PublishJobState::Editing];
    let cancelled = manager.cancel_job(edit_job_id).await.unwrap();
    assert_eq!(cancelled.state, PublishJobState::Cancelled);
}

#[tokio::test]
async fn crash_recovery_skips_accounts_with_live_profile_lock() {
    let tmp = TempDir::new().unwrap();
    let profile_mgr = ProfileManager::new(tmp.path());
    let store = JobStore::open(tmp.path()).unwrap();

    let video = create_dummy_video(&tmp, "live.mp4", b"live-video-bytes");
    let req = sample_request("acct_live", video, "运行中的任务");
    let key = derive_idempotency_key(&req).unwrap();
    let mut rec = PublishJobRecord::new_pending(req, key, None);
    rec.state = PublishJobState::Uploading;
    let (created, _) = store.create_or_deduplicate(rec).unwrap();

    // Hold the OS advisory lock for acct_live (simulating another live worker).
    let live_guard = profile_mgr
        .acquire_lock(&AccountId::new("acct_live").unwrap())
        .await
        .unwrap();

    let (factory, _) = QueuedDriverFactory::new(vec![]);
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        Arc::new(factory),
        None,
    )
    .unwrap();

    // Must NOT have clobbered the live uploading job!
    let still_uploading = manager.get_status(&created.job_id).await.unwrap();
    assert_eq!(still_uploading.state, PublishJobState::Uploading);

    // Once the live lock is dropped (simulating crash), recovery transitions it safely.
    drop(live_guard);
    let recovered = manager.recover_interrupted_jobs().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].job_id, created.job_id);
    assert_eq!(recovered[0].state, PublishJobState::NeedsIntervention);
}

// ---------------------------------------------------------------------------
// 3. Concurrent Multi-Account Publishing & Per-Account Serialization
// ---------------------------------------------------------------------------

struct ConcurrencyTrackingFactory {
    /// Barrier shared between the first job on `account_a` and `account_b` to
    /// prove different accounts execute concurrently.
    cross_account_barrier: Arc<Barrier>,
    barrier_seen: Mutex<HashMap<String, bool>>,
    /// Per-account in-flight driver counters to prove same-account jobs never overlap.
    in_flight_per_account: Arc<Mutex<HashMap<String, usize>>>,
    max_concurrent_per_account: Arc<Mutex<HashMap<String, usize>>>,
}

impl ConcurrencyTrackingFactory {
    fn new() -> Self {
        Self {
            cross_account_barrier: Arc::new(Barrier::new(2)),
            barrier_seen: Mutex::new(HashMap::new()),
            in_flight_per_account: Arc::new(Mutex::new(HashMap::new())),
            max_concurrent_per_account: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn max_for(&self, account: &str) -> usize {
        *self
            .max_concurrent_per_account
            .lock()
            .unwrap()
            .get(account)
            .unwrap_or(&0)
    }
}

struct TrackingDriver {
    inner: MockBrowserDriver,
    account: String,
    in_flight: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for TrackingDriver {
    fn drop(&mut self) {
        let mut map = self.in_flight.lock().unwrap();
        if let Some(v) = map.get_mut(&self.account) {
            *v = v.saturating_sub(1);
        }
    }
}

#[async_trait]
impl BrowserDriver for TrackingDriver {
    async fn goto(&self, url: &str) -> BrowserResult<()> {
        self.inner.goto(url).await
    }
    async fn current_url(&self) -> BrowserResult<String> {
        self.inner.current_url().await
    }
    async fn page_text(&self) -> BrowserResult<String> {
        self.inner.page_text().await
    }
    async fn query_exists(&self, selector: &str) -> BrowserResult<bool> {
        self.inner.query_exists(selector).await
    }
    async fn evaluate_bool(&self, js_expression: &str) -> BrowserResult<bool> {
        self.inner.evaluate_bool(js_expression).await
    }
    async fn accessibility_snapshot(&self) -> BrowserResult<String> {
        self.inner.accessibility_snapshot().await
    }
    async fn accessibility_summary(&self) -> BrowserResult<String> {
        self.inner.accessibility_summary().await
    }
    async fn screenshot_png(&self) -> BrowserResult<Vec<u8>> {
        self.inner.screenshot_png().await
    }
    async fn click_selector(&self, selector: &str) -> BrowserResult<()> {
        self.inner.click_selector(selector).await
    }
    async fn upload_files(&self, selector: &str, files: &[PathBuf]) -> BrowserResult<()> {
        self.inner.upload_files(selector, files).await
    }
    async fn scroll_into_view(&self, selector: &str) -> BrowserResult<()> {
        self.inner.scroll_into_view(selector).await
    }
    async fn element_center(&self, selector: &str) -> BrowserResult<(f64, f64)> {
        self.inner.element_center(selector).await
    }
    async fn move_mouse(&self, x: f64, y: f64) -> BrowserResult<()> {
        self.inner.move_mouse(x, y).await
    }
    async fn click_at(&self, x: f64, y: f64) -> BrowserResult<()> {
        self.inner.click_at(x, y).await
    }
    async fn type_char(&self, ch: &str) -> BrowserResult<()> {
        self.inner.type_char(ch).await
    }
    async fn press_key(&self, key: &str) -> BrowserResult<()> {
        self.inner.press_key(key).await
    }
    async fn clear_active_input(&self) -> BrowserResult<()> {
        self.inner.clear_active_input().await
    }
    async fn find_first_selector(
        &self,
        selectors: &[douyin_mcp_browser::SelectorCandidate],
    ) -> BrowserResult<Option<douyin_mcp_browser::ResolvedElement>> {
        self.inner.find_first_selector(selectors).await
    }
    async fn close(&self) -> BrowserResult<()> {
        self.inner.close().await
    }
}

#[async_trait]
impl BrowserDriverFactory for ConcurrencyTrackingFactory {
    async fn create_driver(
        &self,
        account_id: &AccountId,
        _profile_dir: &Path,
        _cdp_endpoint: Option<&str>,
    ) -> BrowserResult<Box<dyn BrowserDriver>> {
        let acct = account_id.as_str().to_string();
        {
            let mut in_flight = self.in_flight_per_account.lock().unwrap();
            let cur = in_flight.entry(acct.clone()).or_insert(0);
            *cur += 1;
            let mut max_map = self.max_concurrent_per_account.lock().unwrap();
            let max_entry = max_map.entry(acct.clone()).or_insert(0);
            if *cur > *max_entry {
                *max_entry = *cur;
            }
        }

        // First job on account_a and first job on account_b synchronize at the barrier.
        // If different accounts serialized, this would deadlock and trip the test timeout!
        let should_wait_barrier = {
            let mut seen = self.barrier_seen.lock().unwrap();
            if !seen.contains_key(&acct) {
                seen.insert(acct.clone(), true);
                true
            } else {
                false
            }
        };
        if should_wait_barrier {
            tokio::time::timeout(Duration::from_secs(3), self.cross_account_barrier.wait())
                .await
                .map_err(|_| {
                    BrowserError::LaunchFailed(
                        "cross-account concurrency barrier timed out".to_string(),
                    )
                })?;
        }

        // Brief delay to maximize overlap opportunity for same-account jobs.
        tokio::time::sleep(Duration::from_millis(30)).await;

        let driver = build_happy_path_driver("并发测试视频");
        Ok(Box::new(TrackingDriver {
            inner: driver,
            account: acct,
            in_flight: Arc::clone(&self.in_flight_per_account),
        }))
    }
}

#[tokio::test]
async fn multi_account_jobs_run_concurrently_while_same_account_jobs_serialize() {
    let tmp = TempDir::new().unwrap();
    let v_a1 = create_dummy_video(&tmp, "a1.mp4", b"acct-a-job-1");
    let v_a2 = create_dummy_video(&tmp, "a2.mp4", b"acct-a-job-2");
    let v_b1 = create_dummy_video(&tmp, "b1.mp4", b"acct-b-job-1");

    let req_a1 = sample_request("account_a", v_a1, "并发测试视频");
    let req_a2 = sample_request("account_a", v_a2, "并发测试视频");
    let req_b1 = sample_request("account_b", v_b1, "并发测试视频");

    let factory = Arc::new(ConcurrencyTrackingFactory::new());
    let manager = PublishJobManager::new(
        tmp.path(),
        PublisherConfig::deterministic_fast(),
        factory.clone(),
        None,
    )
    .unwrap();

    // Submit 2 jobs on account_a and 1 job on account_b concurrently.
    let j_a1 = manager.submit_job(req_a1, None).await.unwrap();
    let j_a2 = manager.submit_job(req_a2, None).await.unwrap();
    let j_b1 = manager.submit_job(req_b1, None).await.unwrap();

    let (r_a1, r_a2, r_b1) = tokio::join!(
        manager.wait_for_settled(&j_a1.job_id, Duration::from_secs(8)),
        manager.wait_for_settled(&j_a2.job_id, Duration::from_secs(8)),
        manager.wait_for_settled(&j_b1.job_id, Duration::from_secs(8)),
    );

    assert_eq!(r_a1.unwrap().state, PublishJobState::Published);
    assert_eq!(r_a2.unwrap().state, PublishJobState::Published);
    assert_eq!(r_b1.unwrap().state, PublishJobState::Published);

    // Same account must NEVER exceed 1 concurrent browser session.
    assert_eq!(
        factory.max_for("account_a"),
        1,
        "two jobs on account_a must serialize cleanly"
    );
    assert_eq!(factory.max_for("account_b"), 1);

    // Both isolated profile directories exist cleanly.
    assert!(tmp.path().join("profiles").join("account_a").is_dir());
    assert!(tmp.path().join("profiles").join("account_b").is_dir());
}

// ---------------------------------------------------------------------------
// 4. Cross-Platform Chrome Discovery & Candidate Path Resolution
// ---------------------------------------------------------------------------

#[test]
fn cross_platform_chrome_candidate_paths_cover_linux_macos_and_windows() {
    // Linux
    let linux_paths = chrome_candidate_paths_for(HostPlatform::Linux, None, None, None, None);
    let linux_strs: Vec<String> = linux_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert!(linux_strs.contains(&"/usr/bin/google-chrome".to_string()));
    assert!(linux_strs.contains(&"/usr/bin/google-chrome-stable".to_string()));
    assert!(linux_strs.contains(&"/usr/bin/chromium".to_string()));
    assert!(linux_strs.contains(&"/usr/bin/chromium-browser".to_string()));
    assert!(chrome_binary_names_for(HostPlatform::Linux).contains(&"google-chrome-stable"));

    // macOS (including ~/Applications)
    let mac_paths = chrome_candidate_paths_for(
        HostPlatform::MacOs,
        Some(Path::new("/Users/tester")),
        None,
        None,
        None,
    );
    let mac_strs: Vec<String> = mac_paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert!(
        mac_strs.contains(&"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into())
    );
    assert!(mac_strs.contains(
        &"/Users/tester/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into()
    ));
    assert!(chrome_binary_names_for(HostPlatform::MacOs).contains(&"Google Chrome"));

    // Windows (Program Files, Program Files (x86), LocalAppData)
    let win_paths = chrome_candidate_paths_for(
        HostPlatform::Windows,
        None,
        Some(Path::new("C:/Program Files")),
        Some(Path::new("C:/Program Files (x86)")),
        Some(Path::new("C:/Users/tester/AppData/Local")),
    );
    assert!(win_paths.iter().any(|p| {
        let s = p.to_string_lossy();
        s.contains("Program Files") && s.ends_with("chrome.exe")
    }));
    assert!(win_paths.iter().any(|p| {
        let s = p.to_string_lossy();
        s.contains("AppData") && s.ends_with("chrome.exe")
    }));
    assert!(chrome_binary_names_for(HostPlatform::Windows).contains(&"chrome.exe"));
}

#[test]
fn chrome_discovery_honors_env_precedence_path_fallback_and_actionable_errors() {
    let tmp = TempDir::new().unwrap();
    let explicit_bin = tmp.path().join("explicit-chrome");
    let env_path_bin = tmp.path().join("douyin-chrome-path");
    let env_bin_bin = tmp.path().join("douyin-chrome-bin");
    let fallback_bin = tmp.path().join("chrome-path-fallback");
    let path_dir = tmp.path().join("bin");
    fs::create_dir_all(&path_dir).unwrap();
    let path_chrome = path_dir.join("google-chrome-stable");

    for f in [
        &explicit_bin,
        &env_path_bin,
        &env_bin_bin,
        &fallback_bin,
        &path_chrome,
    ] {
        fs::write(f, b"#!/bin/sh\n").unwrap();
    }

    // 1. Explicit override beats all env vars.
    let found = discover_chrome_binary_with_lookup(
        Some(&explicit_bin),
        |k| match k {
            ENV_CHROME_PATH => Some(env_path_bin.to_string_lossy().into_owned()),
            _ => None,
        },
        None,
        HostPlatform::Linux,
    )
    .unwrap();
    assert_eq!(found, explicit_bin);

    // 2. DOUYIN_CHROME_PATH beats DOUYIN_CHROME_BIN and CHROME_PATH.
    let found = discover_chrome_binary_with_lookup(
        None,
        |k| match k {
            ENV_CHROME_PATH => Some(env_path_bin.to_string_lossy().into_owned()),
            ENV_CHROME_BIN => Some(env_bin_bin.to_string_lossy().into_owned()),
            ENV_CHROME_PATH_FALLBACK => Some(fallback_bin.to_string_lossy().into_owned()),
            _ => None,
        },
        None,
        HostPlatform::Linux,
    )
    .unwrap();
    assert_eq!(found, env_path_bin);

    // 3. DOUYIN_CHROME_BIN beats CHROME_PATH.
    let found = discover_chrome_binary_with_lookup(
        None,
        |k| match k {
            ENV_CHROME_BIN => Some(env_bin_bin.to_string_lossy().into_owned()),
            ENV_CHROME_PATH_FALLBACK => Some(fallback_bin.to_string_lossy().into_owned()),
            _ => None,
        },
        None,
        HostPlatform::Linux,
    )
    .unwrap();
    assert_eq!(found, env_bin_bin);

    // 4. PATH lookup finds platform binary when standard paths don't exist (use Windows platform on Linux so standard paths don't exist, or custom PATH).
    let win_path_dir = tmp.path().join("win_bin");
    fs::create_dir_all(&win_path_dir).unwrap();
    let win_chrome = win_path_dir.join("chrome.exe");
    fs::write(&win_chrome, b"MZ").unwrap();
    let path_os = OsString::from(win_path_dir.as_os_str());
    let found =
        discover_chrome_binary_with_lookup(None, |_| None, Some(&path_os), HostPlatform::Windows)
            .unwrap();
    assert_eq!(found, win_chrome);

    // 5. Missing Chrome produces actionable error mentioning DOUYIN_CHROME_PATH and --cdp-endpoint.
    let err = discover_chrome_binary_with_lookup(None, |_| None, None, HostPlatform::Windows)
        .unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, BrowserError::ChromeNotFound(_)));
    assert!(msg.contains(ENV_CHROME_PATH), "missing env hint: {msg}");
    assert!(
        msg.contains("--cdp-endpoint"),
        "missing cdp-endpoint hint: {msg}"
    );
}

// ---------------------------------------------------------------------------
// 5. Unreachable CDP Endpoint & Zero Secret/Cookie Leakage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unreachable_cdp_endpoint_returns_actionable_error_without_leaking_secrets() {
    // Bind an ephemeral port and immediately drop it so connections fail deterministically.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let secret_endpoint = format!(
        "http://operator:super_secret_pw@127.0.0.1:{port}/json/version?token=tok_987654&sid_tt=cookie_secret_xyz"
    );

    let err = match CdpBrowserDriver::connect(CdpConfig::attach_endpoint(&secret_endpoint)).await {
        Ok(_) => panic!("expected unreachable CDP endpoint to fail"),
        Err(err) => err,
    };
    let msg = err.to_string();

    assert!(
        matches!(err, BrowserError::AttachFailed(_)),
        "expected AttachFailed, got: {err:?}"
    );
    assert!(
        msg.contains("--remote-debugging-port"),
        "error should include actionable --remote-debugging-port guidance: {msg}"
    );
    // Zero secret/credential leakage!
    assert!(!msg.contains("super_secret_pw"), "password leaked: {msg}");
    assert!(!msg.contains("tok_987654"), "query token leaked: {msg}");
    assert!(!msg.contains("cookie_secret_xyz"), "cookie leaked: {msg}");
}

#[tokio::test]
async fn cdp_sanitization_and_diagnostic_bundle_never_leak_secrets_or_cookies() {
    // Invalid endpoint with embedded credentials & tokens must be sanitized in error output.
    let bad = "ftp://admin:hunter2@127.0.0.1:9222/path?access_token=abc999#frag";
    let err = validate_cdp_endpoint(bad).unwrap_err();
    let err_msg = err.to_string();
    assert!(!err_msg.contains("hunter2"));
    assert!(!err_msg.contains("abc999"));
    assert_eq!(
        sanitize_cdp_endpoint("ws://user:pass@127.0.0.1:9222/devtools/browser/1?token=secret"),
        "ws://127.0.0.1:9222/devtools/browser/1"
    );

    // sanitize_diagnostic_text redacts URL userinfo, cookies, x-tt-token, bearer, phone, OTP.
    let dirty = "ws://ops:my_secret_pass@127.0.0.1:9222 Cookie: sid_tt=abc123; ttwid=def456\n\
                 x-tt-token: tt_secret_header_value\n\
                 Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret\n\
                 手机号 13912345678 验证码 654321";
    let clean = sanitize_diagnostic_text(dirty);
    for forbidden in [
        "my_secret_pass",
        "abc123",
        "def456",
        "tt_secret_header_value",
        "eyJhbGciOiJIUzI1NiJ9",
        "13912345678",
        "654321",
    ] {
        assert!(
            !clean.contains(forbidden),
            "secret '{forbidden}' leaked into sanitized text: {clean}"
        );
    }

    // Diagnostic bundle on disk must also contain zero secrets.
    let tmp = TempDir::new().unwrap();
    let driver = MockBrowserDriver::with_state(
        MockPageState::new(
            "https://creator.douyin.com/creator-micro/content/upload?sessionid=leak_sess_1",
            "安全验证 Cookie: sessionid=leak_sess_2 验证码 889900 手机 13800138000",
        )
        .with_accessibility_snapshot("[textbox] password=topsecret_pw"),
    );
    let trace = vec![StepTraceEntry::new(
        "publishing",
        "click_publish",
        "error",
        "Set-Cookie: odin_tt=leak_odin_3; Bearer secret_bearer_4",
    )];

    let bundle = capture_diagnostic_bundle(
        tmp.path(),
        "run-sanitize-test",
        Some(&driver),
        "publishing",
        "needs_intervention",
        "cookie=leak_cookie_5",
        &trace,
    )
    .await
    .unwrap();

    for path in [
        Some(bundle.metadata_path),
        Some(bundle.trace_path),
        bundle.accessibility_path,
    ]
    .into_iter()
    .flatten()
    {
        let content = fs::read_to_string(&path).unwrap();
        for secret in [
            "leak_sess_1",
            "leak_sess_2",
            "889900",
            "13800138000",
            "topsecret_pw",
            "leak_odin_3",
            "secret_bearer_4",
            "leak_cookie_5",
        ] {
            assert!(
                !content.contains(secret),
                "secret '{secret}' leaked into diagnostic file '{}': {content}",
                path.display()
            );
        }
    }
}
