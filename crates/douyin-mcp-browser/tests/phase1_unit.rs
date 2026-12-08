use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use douyin_mcp_browser::{
    build_launch_args, classify_auth_state, discover_chrome_binary, validate_cdp_endpoint,
    AccountId, AuthSniffConfig, AuthSniffer, AuthState, BrowserDriver, BrowserError,
    MockBrowserDriver, MockPageState, ProfileManager, CREATOR_UPLOAD_URL, MAX_ACCOUNT_ID_LEN,
    UPLOAD_INPUT_SELECTOR,
};
use tempfile::TempDir;
use tokio::sync::Barrier;

// ---------------------------------------------------------------------------
// 1. AccountId validation
// ---------------------------------------------------------------------------

#[test]
fn account_id_accepts_valid_identifiers() {
    for valid in [
        "default",
        "account_1",
        "brand-A",
        "A0_b-9",
        &"a".repeat(MAX_ACCOUNT_ID_LEN),
    ] {
        let id = AccountId::new(valid).expect("expected valid account_id");
        assert_eq!(id.as_str(), valid);
        assert_eq!(id.to_string(), valid);
    }
}

#[test]
fn account_id_rejects_path_traversal_and_invalid_inputs() {
    let too_long = "a".repeat(MAX_ACCOUNT_ID_LEN + 1);
    let invalid_cases = [
        "",
        ".",
        "..",
        "../etc/passwd",
        "foo/bar",
        r"foo\bar",
        "account with spaces",
        "acct@domain.com",
        "中文账号",
        "null\0byte",
        too_long.as_str(),
    ];

    for raw in invalid_cases {
        let err = AccountId::new(raw).expect_err(&format!("expected rejection for '{raw}'"));
        assert!(
            matches!(err, BrowserError::InvalidAccountId(_)),
            "unexpected error for '{raw}': {err:?}"
        );
    }
}

#[test]
fn account_id_serde_roundtrip_and_rejection() {
    let id = AccountId::new("creator_01").unwrap();
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, "\"creator_01\"");

    let parsed: AccountId = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, id);

    let bad: Result<AccountId, _> = serde_json::from_str("\"../escape\"");
    assert!(bad.is_err());
}

// ---------------------------------------------------------------------------
// 2. Profile directory creation & Unix 0700 permissions
// ---------------------------------------------------------------------------

#[test]
fn profile_dir_creation_and_unix_0700_permissions() {
    let tmp = TempDir::new().unwrap();
    let manager = ProfileManager::new(tmp.path());
    let account = AccountId::new("brand_main").unwrap();

    let dir = manager.ensure_profile_dir(&account).unwrap();
    assert_eq!(dir, tmp.path().join("profiles").join("brand_main"));
    assert!(dir.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let root_mode = fs::metadata(manager.profiles_root())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            root_mode, 0o700,
            "profiles root must be 0700, got {root_mode:o}"
        );

        let profile_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            profile_mode, 0o700,
            "account profile dir must be 0700, got {profile_mode:o}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Per-account serial execution lock
// ---------------------------------------------------------------------------

#[tokio::test]
async fn same_account_lock_serializes_concurrent_tasks() {
    let tmp = TempDir::new().unwrap();
    let manager = Arc::new(ProfileManager::new(tmp.path()));
    let account = AccountId::new("serial_acct").unwrap();

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let mgr = Arc::clone(&manager);
        let acct = account.clone();
        let active = Arc::clone(&in_flight);
        let max_seen = Arc::clone(&max_concurrent);

        handles.push(tokio::spawn(async move {
            let _guard = mgr.acquire_lock(&acct).await.unwrap();
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_seen.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            active.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "tasks for the same account must never overlap"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let lock_file = manager.profile_dir(&account).join(".douyin-mcp.lock");
        let mode = fs::metadata(&lock_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "lock file must be 0600, got {mode:o}");
    }
}

#[tokio::test]
async fn different_accounts_run_concurrently() {
    let tmp = TempDir::new().unwrap();
    let manager = Arc::new(ProfileManager::new(tmp.path()));
    let acct_a = AccountId::new("acct_alpha").unwrap();
    let acct_b = AccountId::new("acct_beta").unwrap();

    // Both tasks must reach the barrier while holding their respective locks.
    // If different accounts serialized, this would deadlock and trip the timeout.
    let barrier = Arc::new(Barrier::new(2));

    let mgr_a = Arc::clone(&manager);
    let bar_a = Arc::clone(&barrier);
    let task_a = tokio::spawn(async move {
        let _guard = mgr_a.acquire_lock(&acct_a).await.unwrap();
        bar_a.wait().await;
    });

    let mgr_b = Arc::clone(&manager);
    let bar_b = Arc::clone(&barrier);
    let task_b = tokio::spawn(async move {
        let _guard = mgr_b.acquire_lock(&acct_b).await.unwrap();
        bar_b.wait().await;
    });

    tokio::time::timeout(Duration::from_secs(2), async {
        task_a.await.unwrap();
        task_b.await.unwrap();
    })
    .await
    .expect("different accounts should acquire locks concurrently");
}

// ---------------------------------------------------------------------------
// 4. Chrome binary discovery, headed launch args & CDP endpoint validation
// ---------------------------------------------------------------------------

#[test]
fn chrome_discovery_honors_explicit_override_and_rejects_missing_file() {
    let tmp = TempDir::new().unwrap();
    let fake_chrome = tmp.path().join("fake-chrome");
    fs::write(&fake_chrome, b"#!/bin/sh\n").unwrap();

    let found = discover_chrome_binary(Some(&fake_chrome)).unwrap();
    assert_eq!(found, fake_chrome);

    let missing = tmp.path().join("does-not-exist");
    let err = discover_chrome_binary(Some(&missing)).unwrap_err();
    assert!(matches!(err, BrowserError::ChromeNotFound(_)));
}

#[test]
fn launch_args_enforce_headed_mode_and_stealth_flags() {
    let args = build_launch_args((1440, 900), &["--lang=zh-CN".to_string()]).unwrap();
    assert!(args
        .iter()
        .any(|a| a == "--disable-blink-features=AutomationControlled"));
    assert!(args.iter().any(|a| a == "--window-size=1440,900"));
    assert!(args.iter().any(|a| a == "--lang=zh-CN"));

    for forbidden in ["--headless", "--headless=new", "--HEADLESS=old"] {
        let err = build_launch_args((1280, 800), &[forbidden.to_string()]).unwrap_err();
        assert!(
            matches!(err, BrowserError::InvalidConfig(_)),
            "expected headless flag '{forbidden}' to be rejected"
        );
    }
}

#[test]
fn cdp_endpoint_validation() {
    for valid in [
        "http://127.0.0.1:9222",
        "https://chrome.internal:9222/json/version",
        "ws://127.0.0.1:9222/devtools/browser/1234",
        "wss://remote.example.com/devtools/browser/abcd",
    ] {
        assert!(
            validate_cdp_endpoint(valid).is_ok(),
            "expected valid endpoint: {valid}"
        );
    }

    for invalid in [
        "",
        "   ",
        "not-a-url",
        "file:///etc/passwd",
        "ftp://127.0.0.1:9222",
        "http://",
        "ws://:9222",
    ] {
        let err = validate_cdp_endpoint(invalid)
            .expect_err(&format!("expected invalid endpoint: {invalid}"));
        assert!(matches!(err, BrowserError::InvalidEndpoint(_)));
    }
}

// ---------------------------------------------------------------------------
// 5. AuthSniffer state machine & classifier tests
// ---------------------------------------------------------------------------

#[test]
fn classifier_distinguishes_login_tab_from_risk_control() {
    // Standard Douyin login page includes a "验证码登录" tab alongside "扫码登录";
    // that must classify as AwaitingAuth, NOT NeedsIntervention.
    let state = classify_auth_state(
        "https://creator.douyin.com/",
        "扫码登录 验证码登录 密码登录 打开抖音扫一扫",
        false,
    );
    assert!(matches!(state, AuthState::AwaitingAuth { .. }));

    // Risk-control slider challenge must immediately classify as NeedsIntervention.
    let challenge = classify_auth_state(
        "https://creator.douyin.com/creator-micro/content/upload",
        "请完成安全验证 拖动滑块完成拼图",
        false,
    );
    assert!(matches!(challenge, AuthState::NeedsIntervention { .. }));
}

#[tokio::test]
async fn auth_sniffer_returns_authenticated_immediately_when_logged_in() {
    let driver = MockBrowserDriver::with_state(
        MockPageState::new(
            CREATOR_UPLOAD_URL,
            "发布视频 点击上传 或直接将视频文件拖入此区域",
        )
        .with_selector(UPLOAD_INPUT_SELECTOR),
    );

    let sniffer = AuthSniffer::new(AuthSniffConfig {
        poll_interval: Duration::from_millis(10),
        jitter: Duration::from_millis(0),
        timeout: Duration::from_secs(2),
        ..AuthSniffConfig::default()
    });

    let mut observed = Vec::new();
    let result = sniffer
        .wait_for_auth(&driver, |s| observed.push(s.clone()))
        .await
        .unwrap();

    assert_eq!(result, AuthState::Authenticated);
    assert_eq!(observed, vec![AuthState::Authenticated]);
    assert_eq!(driver.visited_urls(), vec![CREATOR_UPLOAD_URL.to_string()]);
}

#[tokio::test]
async fn auth_sniffer_auto_resumes_after_qr_login_transition() {
    let driver = MockBrowserDriver::with_states(vec![
        MockPageState::new(
            "https://creator.douyin.com/login",
            "扫码登录 打开抖音扫一扫",
        ),
        MockPageState::new(
            "https://creator.douyin.com/login",
            "扫码登录 打开抖音扫一扫",
        ),
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频 高清发布")
            .with_selector(UPLOAD_INPUT_SELECTOR),
    ]);

    let sniffer = AuthSniffer::new(AuthSniffConfig {
        poll_interval: Duration::from_millis(10),
        jitter: Duration::from_millis(5),
        timeout: Duration::from_secs(2),
        ..AuthSniffConfig::default()
    });

    let mut transitions = Vec::new();
    let result = sniffer
        .wait_for_auth(&driver, |s| transitions.push(s.clone()))
        .await
        .unwrap();

    assert_eq!(result, AuthState::Authenticated);
    assert_eq!(transitions.len(), 2);
    assert!(matches!(transitions[0], AuthState::AwaitingAuth { .. }));
    assert_eq!(transitions[1], AuthState::Authenticated);
}

#[tokio::test]
async fn auth_sniffer_pauses_immediately_on_risk_control_captcha() {
    let driver = MockBrowserDriver::with_states(vec![
        MockPageState::new(
            "https://verifycenter.douyin.com/verify/captcha",
            "安全验证 请完成以下验证 拖动滑块",
        ),
        // Even if a later state were authenticated, sniffer must NEVER continue past CAPTCHA.
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR),
    ]);

    let sniffer = AuthSniffer::new(AuthSniffConfig {
        poll_interval: Duration::from_millis(10),
        jitter: Duration::from_millis(0),
        timeout: Duration::from_secs(2),
        ..AuthSniffConfig::default()
    });

    let mut transitions = Vec::new();
    let result = sniffer
        .wait_for_auth(&driver, |s| transitions.push(s.clone()))
        .await
        .unwrap();

    assert!(matches!(result, AuthState::NeedsIntervention { .. }));
    assert_eq!(transitions.len(), 1);
    assert!(matches!(
        transitions[0],
        AuthState::NeedsIntervention { .. }
    ));
}

#[tokio::test]
async fn auth_sniffer_returns_timeout_cleanly_when_user_never_logs_in() {
    let driver = MockBrowserDriver::with_state(MockPageState::new(
        "https://creator.douyin.com/login",
        "扫码登录",
    ));

    let sniffer = AuthSniffer::new(AuthSniffConfig {
        poll_interval: Duration::from_millis(15),
        jitter: Duration::from_millis(0),
        timeout: Duration::from_millis(60),
        ..AuthSniffConfig::default()
    });

    let err = sniffer.wait_for_auth(&driver, |_| {}).await.unwrap_err();
    assert!(matches!(err, BrowserError::AuthTimeout { .. }));
}

#[tokio::test]
async fn mock_driver_basic_interaction_hooks() {
    let driver = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频")
            .with_selector(UPLOAD_INPUT_SELECTOR)
            .with_selector("button.publish")
            .with_accessibility_snapshot("[button] 发布"),
    );
    driver.set_eval_result("window.__ready === true", true);

    assert!(driver
        .evaluate_bool("window.__ready === true")
        .await
        .unwrap());
    assert_eq!(
        driver.accessibility_snapshot().await.unwrap(),
        "[button] 发布"
    );
    assert!(!driver.screenshot_png().await.unwrap().is_empty());

    driver
        .upload_files(UPLOAD_INPUT_SELECTOR, &[PathBuf::from("/tmp/demo.mp4")])
        .await
        .unwrap();
    driver.click_selector("button.publish").await.unwrap();

    assert_eq!(driver.clicked_selectors(), vec!["button.publish"]);
    assert_eq!(driver.uploaded_files().len(), 1);

    driver.close().await.unwrap();
    assert!(driver.is_closed());
    assert!(matches!(
        driver.current_url().await.unwrap_err(),
        BrowserError::Closed
    ));
}
