use std::fs;
use std::path::PathBuf;

use douyin_mcp_browser::{
    generate_mouse_trajectory, order_candidates_layered, sanitize_diagnostic_text, sanitize_url,
    AccountId, BrowserDriver, BrowserError, HumanInteractor, HumanPacingConfig, MockBrowserDriver,
    MockPageState, PointerPoint, ProfileManager, PublishExecutor, PublishOutcome, PublishRequest,
    PublishStage, PublisherConfig, SelectorCandidate, SelectorRuleset, CREATOR_MANAGE_URL,
    CREATOR_UPLOAD_URL, DEFAULT_RULESET_VERSION, UPLOAD_INPUT_SELECTOR,
};
use tempfile::TempDir;

fn create_dummy_video(dir: &TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, b"fake-mp4-video-payload-bytes").unwrap();
    path
}

fn sample_request(video_path: PathBuf) -> PublishRequest {
    PublishRequest {
        account_id: AccountId::new("creator_phase2").unwrap(),
        video_path,
        title: "Rust 自托管发布测试视频".to_string(),
        caption: "这是一条端到端自动化发布文案".to_string(),
        hashtags: vec!["Rust".to_string(), "#抖音创作".to_string()],
        visibility: None,
        idempotency_key: Some("idem-phase2-001".to_string()),
    }
}

// ---------------------------------------------------------------------------
// 1. Human-like trajectory generator & character-by-character typing
// ---------------------------------------------------------------------------

#[test]
fn mouse_trajectory_is_multi_step_and_lands_within_jitter_bounds() {
    let cfg = HumanPacingConfig::deterministic_fast();
    let from = PointerPoint::new(100.0, 150.0);
    let to = PointerPoint::new(640.0, 420.0);

    for _ in 0..20 {
        let pts = generate_mouse_trajectory(from, to, &cfg);
        assert_eq!(pts.len(), 4, "deterministic_fast uses 4 trajectory steps");

        let last = *pts.last().unwrap();
        let landing_bound = cfg.mouse_jitter_px.min(2.0) + 1e-6;
        assert!(
            (last.x - to.x).abs() <= landing_bound && (last.y - to.y).abs() <= landing_bound,
            "final point {last:?} exceeded landing jitter bound around {to:?}"
        );

        for pt in &pts {
            assert!(pt.x >= 0.0 && pt.y >= 0.0);
        }
    }
}

#[tokio::test]
async fn human_interactor_types_character_by_character_and_moves_mouse_before_click() {
    let driver = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "作品标题").with_selector_at(
            "input.title",
            480.0,
            310.0,
        ),
    );
    let interactor = HumanInteractor::new(HumanPacingConfig::deterministic_fast());

    interactor
        .clear_and_type_human(&driver, "input.title", "你好\nRust!")
        .await
        .unwrap();

    assert_eq!(driver.scrolled_selectors(), vec!["input.title"]);
    assert!(
        driver.mouse_moves().len() >= 4,
        "expected multi-step mouse trajectory before click"
    );
    assert_eq!(driver.clicked_points().len(), 1);
    assert_eq!(driver.clear_input_count(), 1);
    assert_eq!(
        driver.typed_chars(),
        vec!["你", "好", "R", "u", "s", "t", "!"]
    );
    assert_eq!(driver.pressed_keys(), vec!["Enter"]);
}

// ---------------------------------------------------------------------------
// 2. Layered selector ruleset serialization & semantic-first fallback order
// ---------------------------------------------------------------------------

#[test]
fn selector_ruleset_json_roundtrip_and_external_file_load() {
    let default_rules = SelectorRuleset::default_v1();
    assert_eq!(default_rules.version, DEFAULT_RULESET_VERSION);

    let json = default_rules.to_json_pretty().unwrap();
    let parsed = SelectorRuleset::from_json_str(&json).unwrap();
    assert_eq!(parsed, default_rules);

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("selectors.v1.json");
    fs::write(&path, &json).unwrap();
    let loaded = SelectorRuleset::load_from_file(&path).unwrap();
    assert_eq!(loaded, default_rules);
}

#[tokio::test]
async fn layered_selector_resolution_prefers_semantic_over_css_even_when_css_listed_first() {
    let candidates = vec![
        SelectorCandidate::css("button.css-fallback"),
        SelectorCandidate::semantic_exact("button", "发布"),
    ];

    let ordered = order_candidates_layered(&candidates);
    assert!(ordered[0].is_semantic());
    assert!(!ordered[1].is_semantic());

    // When BOTH semantic and CSS match, semantic MUST win.
    let driver_both = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "发布")
            .with_selector("button.css-fallback")
            .with_semantic("button", "发布", "semantic:publish"),
    );
    let resolved = driver_both
        .find_first_selector(&candidates)
        .await
        .unwrap()
        .expect("expected match");
    assert!(resolved.candidate.is_semantic());
    assert_eq!(resolved.handle, "semantic:publish");

    // When semantic is absent, CSS fallback MUST succeed.
    let driver_css_only = MockBrowserDriver::with_state(
        MockPageState::new(CREATOR_UPLOAD_URL, "发布").with_selector("button.css-fallback"),
    );
    let resolved_fallback = driver_css_only
        .find_first_selector(&candidates)
        .await
        .unwrap()
        .expect("expected CSS fallback match");
    assert!(!resolved_fallback.candidate.is_semantic());
    assert_eq!(resolved_fallback.handle, "button.css-fallback");
}

// ---------------------------------------------------------------------------
// 3. Full-chain happy path (draft -> upload -> edit -> dual cover -> publish -> manage)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_chain_happy_path_with_stale_draft_and_dual_cover_remediation() {
    let tmp = TempDir::new().unwrap();
    let video_path = create_dummy_video(&tmp, "demo.mp4");
    let request = sample_request(video_path.clone());

    // State 1: Authenticated upload page with stale draft dialog.
    let state_with_draft =
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频 发现未发布草稿 继续编辑 放弃")
            .with_selector(UPLOAD_INPUT_SELECTOR)
            .with_semantic("button", "放弃", "btn:discard-draft");

    // State 2: Clean upload page ready for file upload.
    let state_clean_upload = MockPageState::new(CREATOR_UPLOAD_URL, "上传视频 点击上传")
        .with_selector(UPLOAD_INPUT_SELECTOR);

    // State 3: Editor ready after upload; Publish Assistant flags 「横/竖双封面缺失」.
    let state_editor_missing_cover = MockPageState::new(
        CREATOR_UPLOAD_URL,
        "作品标题 添加作品简介 发文助手 横/竖双封面缺失 选择封面 发布",
    )
    .with_semantic_at("textbox", "填写作品标题", "input:title", 400.0, 200.0)
    .with_semantic_at("textbox", "添加作品简介", "input:caption", 400.0, 320.0)
    .with_semantic_at("option", "#Rust", "opt:hashtag", 420.0, 360.0)
    .with_semantic_at("button", "选择封面", "btn:select-cover", 520.0, 480.0)
    .with_semantic_at("button", "发布", "btn:publish", 720.0, 820.0);

    // State 4: Cover modal open with horizontal/vertical cover controls + 完成.
    let state_cover_modal =
        MockPageState::new(CREATOR_UPLOAD_URL, "选择封面 设置横封面 设置竖封面 完成")
            .with_semantic_at("button", "设置横封面", "btn:set-h-cover", 420.0, 380.0)
            .with_semantic_at("button", "设置竖封面", "btn:set-v-cover", 560.0, 380.0)
            .with_semantic_at("button", "完成", "btn:cover-done", 660.0, 560.0)
            .with_semantic_at("button", "重新检测", "btn:recheck", 780.0, 460.0);

    // State 5: After clicking 重新检测 -> 「作品未见异常」 & 「封面检测通过」.
    let state_assistant_passed = MockPageState::new(
        CREATOR_UPLOAD_URL,
        "发文助手 作品未见异常 封面检测通过 发布",
    )
    .with_semantic_at("button", "发布", "btn:publish", 720.0, 820.0);

    // State 6: Redirected to /creator-micro/content/manage after clicking 发布.
    let state_manage = MockPageState::new(
        CREATOR_MANAGE_URL,
        "作品管理 发布成功 Rust 自托管发布测试视频",
    );

    let driver = MockBrowserDriver::with_state(state_with_draft);
    driver.on_click_transition("btn:discard-draft", state_clean_upload);
    driver.on_upload_transition(state_editor_missing_cover);
    driver.on_click_transition("btn:select-cover", state_cover_modal);
    driver.on_click_transition("btn:recheck", state_assistant_passed);
    driver.on_click_transition("btn:publish", state_manage);

    let manager = ProfileManager::new(tmp.path());
    let executor = PublishExecutor::new(PublisherConfig::deterministic_fast(), manager);

    let mut stages = Vec::new();
    let result = executor
        .execute(&driver, &request, |evt| stages.push(evt.stage))
        .await
        .unwrap();

    assert_eq!(
        result.outcome,
        PublishOutcome::Published {
            manage_url: CREATOR_MANAGE_URL.to_string(),
            verified_via_manage_page: true,
        }
    );
    assert!(result.diagnostics.is_none());

    // Verify expected stages occurred in order.
    assert!(stages.contains(&PublishStage::DismissingDraft));
    assert!(stages.contains(&PublishStage::Uploading));
    assert!(stages.contains(&PublishStage::Editing));
    assert!(stages.contains(&PublishStage::Checking));
    assert!(stages.contains(&PublishStage::RemediatingCover));
    assert!(stages.contains(&PublishStage::Publishing));
    assert!(stages.contains(&PublishStage::Verifying));
    assert_eq!(stages.last(), Some(&PublishStage::Completed));

    // Verify stale draft discarded, dual cover remediated, and 发布 clicked EXACTLY ONCE.
    let clicks = driver.clicked_selectors();
    assert!(clicks.contains(&"btn:discard-draft".to_string()));
    assert!(clicks.contains(&"btn:select-cover".to_string()));
    assert!(clicks.contains(&"btn:set-h-cover".to_string()));
    assert!(clicks.contains(&"btn:set-v-cover".to_string()));
    assert!(clicks.contains(&"btn:cover-done".to_string()));
    assert!(clicks.contains(&"btn:recheck".to_string()));
    assert_eq!(
        clicks
            .iter()
            .filter(|c| c.as_str() == "btn:publish")
            .count(),
        1,
        "Publish button must be clicked exactly once"
    );

    // Verify video file was uploaded.
    let uploads = driver.uploaded_files();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, vec![video_path]);

    // Verify character-by-character typing happened (title + caption + hashtags).
    let typed: String = driver.typed_chars().concat();
    assert!(typed.contains("Rust 自托管发布测试视频"));
    assert!(typed.contains("#Rust"));
    assert!(typed.contains("#抖音创作"));
}

// ---------------------------------------------------------------------------
// 4. Unrecoverable Publish Assistant error -> NeedsIntervention + diagnostics, NO publish click
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unrecoverable_publish_assistant_error_pauses_with_diagnostics_and_never_publishes() {
    let tmp = TempDir::new().unwrap();
    let video_path = create_dummy_video(&tmp, "copyright.mp4");
    let request = sample_request(video_path);

    let state_upload =
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR);
    let state_editor_violation = MockPageState::new(
        CREATOR_UPLOAD_URL,
        "作品标题 添加作品简介 发文助手 检测到异常 版权风险 无法发布\nCookie: secret=xyz123\n联系电话 13812345678",
    )
    .with_semantic("textbox", "填写作品标题", "input:title")
    .with_semantic("textbox", "添加作品简介", "input:caption")
    .with_semantic("button", "发布", "btn:publish")
    .with_accessibility_snapshot("[region] 发文助手 版权风险 sessionid=topsecret999");

    let driver = MockBrowserDriver::with_state(state_upload);
    driver.on_upload_transition(state_editor_violation);

    let manager = ProfileManager::new(tmp.path());
    let executor = PublishExecutor::new(PublisherConfig::deterministic_fast(), manager);

    let result = executor.execute(&driver, &request, |_| {}).await.unwrap();

    match &result.outcome {
        PublishOutcome::NeedsIntervention { stage, reason } => {
            assert_eq!(*stage, PublishStage::Checking);
            assert!(
                reason.contains("检测到异常")
                    || reason.contains("版权风险")
                    || reason.contains("无法发布")
            );
        }
        other => panic!("expected NeedsIntervention, got {other:?}"),
    }

    // Must NEVER click 「发布」 when Publish Assistant fails.
    assert!(
        !driver
            .clicked_selectors()
            .iter()
            .any(|c| c == "btn:publish"),
        "must not click Publish when Publish Assistant reports an unrecoverable error"
    );

    // Diagnostic bundle must exist and be sanitized (no cookies, sessionids, or phone numbers).
    let bundle = result
        .diagnostics
        .expect("expected diagnostic bundle on NeedsIntervention");
    assert!(bundle.dir.is_dir());
    assert!(bundle.trace_path.is_file());
    assert!(bundle.metadata_path.is_file());
    assert!(bundle.screenshot_path.as_ref().unwrap().is_file());

    let a11y_text = fs::read_to_string(bundle.accessibility_path.unwrap()).unwrap();
    assert!(!a11y_text.contains("xyz123"));
    assert!(!a11y_text.contains("topsecret999"));
    assert!(!a11y_text.contains("13812345678"));
    assert!(a11y_text.contains("<redacted>"));
    assert!(a11y_text.contains("<redacted_phone>"));
}

// ---------------------------------------------------------------------------
// 5. Risk-control / CAPTCHA mid-flow -> immediately pauses without bypassing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn risk_control_captcha_mid_flow_immediately_pauses_with_needs_intervention() {
    let tmp = TempDir::new().unwrap();
    let video_path = create_dummy_video(&tmp, "demo.mov");
    let request = sample_request(video_path);

    let state_upload =
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR);
    let state_captcha = MockPageState::new(
        "https://verifycenter.douyin.com/verify/captcha",
        "请完成安全验证 拖动滑块完成拼图 验证码: 482910",
    )
    .with_semantic("button", "发布", "btn:publish");

    let driver = MockBrowserDriver::with_state(state_upload);
    driver.on_upload_transition(state_captcha);

    let manager = ProfileManager::new(tmp.path());
    let executor = PublishExecutor::new(PublisherConfig::deterministic_fast(), manager);

    let result = executor.execute(&driver, &request, |_| {}).await.unwrap();

    assert!(matches!(
        result.outcome,
        PublishOutcome::NeedsIntervention {
            stage: PublishStage::Uploading,
            ..
        }
    ));
    assert!(!driver
        .clicked_selectors()
        .iter()
        .any(|c| c == "btn:publish"));

    let bundle = result.diagnostics.expect("expected diagnostic bundle");
    let a11y_text = fs::read_to_string(bundle.accessibility_path.unwrap()).unwrap();
    assert!(
        !a11y_text.contains("482910"),
        "SMS/CAPTCHA code must be redacted"
    );
    assert!(a11y_text.contains("<redacted_code>"));
}

// ---------------------------------------------------------------------------
// 6. Uncertain post-publish redirect -> inspects manage page, NEVER double-clicks Publish
// ---------------------------------------------------------------------------

#[tokio::test]
async fn uncertain_post_publish_redirect_checks_manage_page_and_never_double_clicks() {
    let tmp = TempDir::new().unwrap();
    let video_path = create_dummy_video(&tmp, "demo.webm");
    let request = sample_request(video_path);

    let state_upload =
        MockPageState::new(CREATOR_UPLOAD_URL, "上传视频").with_selector(UPLOAD_INPUT_SELECTOR);
    // Editor state already has assistant passing; clicking 「发布」 leaves URL unchanged (uncertain!).
    let state_ready_no_redirect = MockPageState::new(
        CREATOR_UPLOAD_URL,
        "作品标题 添加作品简介 发文助手 作品未见异常 封面检测通过 发布",
    )
    .with_semantic("textbox", "填写作品标题", "input:title")
    .with_semantic("textbox", "添加作品简介", "input:caption")
    .with_semantic("button", "发布", "btn:publish");

    // Case A: Navigating to /creator-micro/content/manage finds the video title already posted.
    let driver_recovered = MockBrowserDriver::with_state(state_upload.clone());
    driver_recovered.on_upload_transition(state_ready_no_redirect.clone());
    driver_recovered.on_goto_transition(
        "/creator-micro/content/manage",
        MockPageState::new(
            CREATOR_MANAGE_URL,
            "作品管理 Rust 自托管发布测试视频 审核中",
        ),
    );

    let manager = ProfileManager::new(tmp.path());
    let executor = PublishExecutor::new(PublisherConfig::deterministic_fast(), manager.clone());

    let res_recovered = executor
        .execute(&driver_recovered, &request, |_| {})
        .await
        .unwrap();
    assert_eq!(
        res_recovered.outcome,
        PublishOutcome::Published {
            manage_url: CREATOR_MANAGE_URL.to_string(),
            verified_via_manage_page: true,
        }
    );
    assert_eq!(
        driver_recovered
            .clicked_selectors()
            .iter()
            .filter(|c| c.as_str() == "btn:publish")
            .count(),
        1,
        "must NEVER double-click Publish"
    );
    assert!(driver_recovered
        .visited_urls()
        .iter()
        .any(|u| u.contains("/creator-micro/content/manage")));

    // Case B: Manage page does NOT contain the title -> NeedsIntervention, still only 1 Publish click.
    let driver_uncertain = MockBrowserDriver::with_state(state_upload);
    driver_uncertain.on_upload_transition(state_ready_no_redirect);
    driver_uncertain.on_goto_transition(
        "/creator-micro/content/manage",
        MockPageState::new(CREATOR_MANAGE_URL, "作品管理 暂无作品"),
    );

    let res_uncertain = executor
        .execute(&driver_uncertain, &request, |_| {})
        .await
        .unwrap();
    assert!(matches!(
        res_uncertain.outcome,
        PublishOutcome::NeedsIntervention {
            stage: PublishStage::Verifying,
            ..
        }
    ));
    assert!(res_uncertain.diagnostics.is_some());
    assert_eq!(
        driver_uncertain
            .clicked_selectors()
            .iter()
            .filter(|c| c.as_str() == "btn:publish")
            .count(),
        1,
        "must NEVER double-click Publish even when manage page does not list video"
    );
}

// ---------------------------------------------------------------------------
// 7. Invalid / missing video file rejected BEFORE touching browser
// ---------------------------------------------------------------------------

#[tokio::test]
async fn invalid_or_missing_video_rejected_before_browser_interaction() {
    let tmp = TempDir::new().unwrap();
    let manager = ProfileManager::new(tmp.path());
    let executor = PublishExecutor::new(PublisherConfig::deterministic_fast(), manager);
    let driver = MockBrowserDriver::with_state(MockPageState::new(CREATOR_UPLOAD_URL, "上传视频"));

    // Missing file
    let req_missing = sample_request(tmp.path().join("nonexistent.mp4"));
    let err = executor
        .execute(&driver, &req_missing, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, BrowserError::InvalidInput(_)));

    // Unsupported extension
    let bad_ext = create_dummy_video(&tmp, "notes.txt");
    let req_bad_ext = sample_request(bad_ext);
    let err = executor
        .execute(&driver, &req_bad_ext, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, BrowserError::InvalidInput(_)));

    // Empty file
    let empty_vid = tmp.path().join("empty.mp4");
    fs::write(&empty_vid, b"").unwrap();
    let req_empty = sample_request(empty_vid);
    let err = executor
        .execute(&driver, &req_empty, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, BrowserError::InvalidInput(_)));

    // Browser must never have been touched!
    assert!(driver.visited_urls().is_empty());
    assert!(driver.uploaded_files().is_empty());
    assert!(driver.clicked_selectors().is_empty());
}

// ---------------------------------------------------------------------------
// 8. Credential hygiene unit checks
// ---------------------------------------------------------------------------

#[test]
fn diagnostics_sanitization_redacts_secrets_and_strips_url_queries() {
    let raw = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret\n\
               Cookie: sessionid=abc123; ttwid=def456\n\
               手机号 13900139000 短信验证码 654321";
    let clean = sanitize_diagnostic_text(raw);
    assert!(!clean.contains("eyJhbGciOiJIUzI1NiJ9"));
    assert!(!clean.contains("abc123"));
    assert!(!clean.contains("def456"));
    assert!(!clean.contains("13900139000"));
    assert!(!clean.contains("654321"));

    let clean_url = sanitize_url(
        "https://creator.douyin.com/creator-micro/content/upload?token=secret123#frag",
    );
    assert_eq!(
        clean_url,
        "https://creator.douyin.com/creator-micro/content/upload"
    );
}
