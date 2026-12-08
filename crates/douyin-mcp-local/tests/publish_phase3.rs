use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use clap::Parser;
use douyin_mcp_browser::{
    AccountId, BrowserDriver, BrowserDriverFactory, BrowserError, BrowserResult, MockBrowserDriver,
    MockPageState, PostPublishReadbackProvider, PublishJobManager, PublishJobState, PublishRequest,
    PublisherConfig, CREATOR_MANAGE_URL, CREATOR_UPLOAD_URL, UPLOAD_INPUT_SELECTOR,
};
use douyin_mcp_common::CapabilityMatrix;
use douyin_mcp_local::{
    auth::AuthManager,
    cli::CliRunner,
    config::{LocalCliArgs, LocalSubcommand, PublishCliAction, PublishVisibilityArg},
    federation::CloudFederation,
    guard::WriteGuard,
    mcp::LocalMcpServer,
    publish::OpenCliReadbackProvider,
};
use rmcp::{
    model::{CallToolRequestParams, ClientConfig},
    transport::{ConfigureCommandExt, TokioChildProcess},
    ServerHandler, ServiceExt,
};
use serde_json::{json, Map, Value};
use tempfile::TempDir;

fn local_bin() -> &'static str {
    env!("CARGO_BIN_EXE_douyin-mcp-local")
}

fn mock_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mock-douyin-open-cli")
}

fn to_args(v: Value) -> Map<String, Value> {
    v.as_object().expect("json object").clone()
}

fn create_dummy_video(dir: &TempDir, name: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, b"dummy-video-bytes-for-phase3").unwrap();
    path
}

fn happy_driver(title: &str) -> MockBrowserDriver {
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
}

impl QueuedDriverFactory {
    fn new(drivers: Vec<MockBrowserDriver>) -> Self {
        Self {
            drivers: Mutex::new(drivers.into()),
        }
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
        let driver = self
            .drivers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| BrowserError::LaunchFailed("no mock driver queued".to_string()))?;
        Ok(Box::new(driver))
    }
}

async fn build_test_server(
    dir: &TempDir,
    read_only: bool,
    drivers: Vec<MockBrowserDriver>,
) -> (LocalMcpServer, Arc<PublishJobManager>) {
    let runner = Arc::new(
        CliRunner::new(
            PathBuf::from(mock_cli_bin()),
            "test",
            None,
            dir.path(),
            Duration::from_secs(5),
        )
        .unwrap(),
    );
    let auth = Arc::new(AuthManager::new(runner.clone(), true));
    let write_guard = Arc::new(WriteGuard::new(runner.clone(), read_only));
    let federation =
        Arc::new(CloudFederation::connect(None, None, Duration::from_millis(100)).await);
    let publish_manager = Arc::new(
        PublishJobManager::new(
            dir.path(),
            PublisherConfig::deterministic_fast(),
            Arc::new(QueuedDriverFactory::new(drivers)),
            None,
        )
        .unwrap(),
    );
    let capabilities = CapabilityMatrix {
        cli_version: "1.0.12".to_string(),
        cli_path: mock_cli_bin().to_string(),
        auth_login: true,
        auth_status: true,
        auth_logout: true,
        video_list: true,
        video_text: true,
        user_favorites: true,
        supports_write_commands: false,
        discovered_commands: vec![],
    };
    let server = LocalMcpServer::with_publish_manager(
        runner,
        auth,
        write_guard,
        federation,
        publish_manager.clone(),
        capabilities,
        dir.path().to_path_buf(),
        read_only,
    );
    (server, publish_manager)
}

// ---------------------------------------------------------------------------
// 1. CLI argument parsing tests (preserving default stdio MCP invocation)
// ---------------------------------------------------------------------------

#[test]
fn cli_parsing_preserves_default_stdio_startup_and_supports_publish_subcommands() {
    // Default stdio invocation with no subcommand.
    let default_args = LocalCliArgs::try_parse_from(["douyin-mcp-local"]).unwrap();
    assert!(default_args.command.is_none());
    assert!(!default_args.read_only);

    // Existing stdio flags still parse with command = None.
    let stdio_args = LocalCliArgs::try_parse_from([
        "douyin-mcp-local",
        "--cli-path",
        "/usr/local/bin/douyin-open-cli",
        "--data-dir",
        "/tmp/douyin-data",
        "--read-only",
        "--no-browser",
        "--cloud-url",
        "https://cloud.example.com/mcp",
        "--cloud-token",
        "tok_123",
    ])
    .unwrap();
    assert!(stdio_args.command.is_none());
    assert!(stdio_args.read_only);
    assert!(stdio_args.no_browser);
    assert_eq!(
        stdio_args.data_dir.as_deref(),
        Some(Path::new("/tmp/douyin-data"))
    );

    // `publish start` with global --data-dir after subcommand.
    let start_args = LocalCliArgs::try_parse_from([
        "douyin-mcp-local",
        "publish",
        "start",
        "--account-id",
        "studio_a",
        "--video",
        "/tmp/demo.mp4",
        "--title",
        "CLI 发布测试",
        "--caption",
        "正文内容",
        "--hashtag",
        "Rust",
        "--hashtag",
        "#抖音",
        "--visibility",
        "friends",
        "--idempotency-key",
        "idem-cli-01",
        "--cdp-endpoint",
        "http://127.0.0.1:9222",
        "--no-wait",
        "--data-dir",
        "/tmp/custom-data",
    ])
    .unwrap();
    assert_eq!(
        start_args.data_dir.as_deref(),
        Some(Path::new("/tmp/custom-data"))
    );
    match start_args.command.unwrap() {
        LocalSubcommand::Publish {
            action: PublishCliAction::Start(s),
        } => {
            assert_eq!(s.account_id, "studio_a");
            assert_eq!(s.video, PathBuf::from("/tmp/demo.mp4"));
            assert_eq!(s.title, "CLI 发布测试");
            assert_eq!(s.caption.as_deref(), Some("正文内容"));
            assert_eq!(s.hashtags, vec!["Rust", "#抖音"]);
            assert_eq!(s.visibility, Some(PublishVisibilityArg::Friends));
            assert_eq!(s.idempotency_key.as_deref(), Some("idem-cli-01"));
            assert_eq!(s.cdp_endpoint.as_deref(), Some("http://127.0.0.1:9222"));
            assert!(s.no_wait);
        }
        other => panic!("unexpected subcommand: {other:?}"),
    }

    // `publish status`, `publish resume`, `publish cancel`.
    let status_args = LocalCliArgs::try_parse_from([
        "douyin-mcp-local",
        "publish",
        "status",
        "--job-id",
        "pub_1",
    ])
    .unwrap();
    assert!(matches!(
        status_args.command,
        Some(LocalSubcommand::Publish {
            action: PublishCliAction::Status { ref job_id }
        }) if job_id == "pub_1"
    ));

    let resume_args = LocalCliArgs::try_parse_from([
        "douyin-mcp-local",
        "publish",
        "resume",
        "--job-id",
        "pub_2",
        "--no-wait",
    ])
    .unwrap();
    assert!(matches!(
        resume_args.command,
        Some(LocalSubcommand::Publish {
            action: PublishCliAction::Resume {
                ref job_id,
                no_wait: true
            }
        }) if job_id == "pub_2"
    ));

    let cancel_args = LocalCliArgs::try_parse_from([
        "douyin-mcp-local",
        "publish",
        "cancel",
        "--job-id",
        "pub_3",
    ])
    .unwrap();
    assert!(matches!(
        cancel_args.command,
        Some(LocalSubcommand::Publish {
            action: PublishCliAction::Cancel { ref job_id }
        }) if job_id == "pub_3"
    ));
}

// ---------------------------------------------------------------------------
// 2. MCP tool registration & --read-only gate enforcement (unit + stdio E2E)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mcp_read_only_gate_hides_and_rejects_write_publish_tools_while_keeping_status() {
    let dir = TempDir::new().unwrap();
    let (ro_server, _) = build_test_server(&dir, true, vec![]).await;

    // In --read-only mode: write publish tools are hidden, status tool remains visible.
    assert!(ro_server.get_tool("douyin_publish_video").is_none());
    assert!(ro_server.get_tool("douyin_publish_resume").is_none());
    assert!(ro_server.get_tool("douyin_publish_cancel").is_none());
    assert!(ro_server.get_tool("douyin_publish_status").is_some());

    // In writable mode: all 4 publish tools are visible.
    let (rw_server, _) = build_test_server(&dir, false, vec![]).await;
    assert!(rw_server.get_tool("douyin_publish_video").is_some());
    assert!(rw_server.get_tool("douyin_publish_status").is_some());
    assert!(rw_server.get_tool("douyin_publish_resume").is_some());
    assert!(rw_server.get_tool("douyin_publish_cancel").is_some());

    // Also verify over real stdio MCP child process with --read-only!
    let data_dir = dir.path().join("stdio-ro-data");
    let cli_state_dir = dir.path().join("stdio-ro-cli");
    fs::create_dir_all(&cli_state_dir).unwrap();

    let cmd = tokio::process::Command::new(local_bin()).configure(|c| {
        c.args([
            "--cli-path",
            mock_cli_bin(),
            "--data-dir",
            &data_dir.display().to_string(),
            "--read-only",
            "--no-browser",
        ]);
        c.env_remove("DOUYIN_PRO_URL");
        c.env_remove("DOUYIN_PRO_TOKEN");
        c.env("MOCK_CLI_STATE_DIR", cli_state_dir.display().to_string());
    });
    let transport = TokioChildProcess::new(cmd).unwrap();
    let client = ClientConfig::default().serve(transport).await.unwrap();

    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(names.contains(&"douyin_publish_status"));
    assert!(!names.contains(&"douyin_publish_video"));
    assert!(!names.contains(&"douyin_publish_resume"));
    assert!(!names.contains(&"douyin_publish_cancel"));

    // Calling disabled write publish tool directly MUST be rejected.
    let err = client
        .call_tool(
            CallToolRequestParams::new("douyin_publish_video").with_arguments(to_args(json!({
                "video_path": "/tmp/nonexistent.mp4",
                "title": "blocked"
            }))),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("read-only"),
        "expected read-only rejection error, got: {err}"
    );

    let err_resume = client
        .call_tool(
            CallToolRequestParams::new("douyin_publish_resume")
                .with_arguments(to_args(json!({ "job_id": "pub_x" }))),
        )
        .await
        .unwrap_err();
    assert!(err_resume.to_string().contains("read-only"));

    let err_cancel = client
        .call_tool(
            CallToolRequestParams::new("douyin_publish_cancel")
                .with_arguments(to_args(json!({ "job_id": "pub_x" }))),
        )
        .await
        .unwrap_err();
    assert!(err_cancel.to_string().contains("read-only"));

    let _ = client.cancel().await;
}

// ---------------------------------------------------------------------------
// 3. End-to-end MCP tool flow via PublishJobManager (submit, status, resume, cancel)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mcp_publish_manager_end_to_end_submit_status_resume_and_cancel() {
    let dir = TempDir::new().unwrap();
    let video = create_dummy_video(&dir, "mcp_flow.mp4");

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
    let driver_ok = happy_driver("MCP 端到端测试视频");

    let (_server, manager) = build_test_server(&dir, false, vec![driver_risk, driver_ok]).await;

    let req = PublishRequest {
        account_id: AccountId::new("default").unwrap(),
        video_path: video,
        title: "MCP 端到端测试视频".to_string(),
        caption: "通过 MCP 异步提交与恢复".to_string(),
        hashtags: vec!["Rust".to_string()],
        visibility: None,
        idempotency_key: Some("idem-mcp-e2e-1".to_string()),
    };

    let submitted = manager.submit_job(req.clone(), None).await.unwrap();
    assert_eq!(submitted.state, PublishJobState::Pending);

    let paused = manager
        .wait_for_settled(&submitted.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(paused.state, PublishJobState::NeedsIntervention);

    // Duplicate submit while paused returns the same job_id.
    let dup = manager.submit_job(req, None).await.unwrap();
    assert!(dup.deduplicated);
    assert_eq!(dup.job_id, submitted.job_id);

    // Resume reaches published.
    let resumed = manager.resume_job(&submitted.job_id).await.unwrap();
    assert_eq!(resumed.state, PublishJobState::AwaitingAuth);

    let finished = manager
        .wait_for_settled(&submitted.job_id, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(finished.state, PublishJobState::Published);

    // Cancel after published is refused.
    let cancel_err = manager.cancel_job(&submitted.job_id).await.unwrap_err();
    assert!(matches!(cancel_err, BrowserError::InvalidJobOperation(_)));
}

// ---------------------------------------------------------------------------
// 4. Optional non-blocking douyin-open-cli readback provider
// ---------------------------------------------------------------------------

#[tokio::test]
async fn open_cli_readback_skips_cleanly_when_unauthenticated_and_matches_when_logged_in() {
    let dir = TempDir::new().unwrap();
    let video = create_dummy_video(&dir, "readback.mp4");

    let runner = Arc::new(
        CliRunner::new(
            PathBuf::from(mock_cli_bin()),
            "test",
            Some("readback_test".to_string()),
            dir.path(),
            Duration::from_secs(5),
        )
        .unwrap(),
    );
    let auth = Arc::new(AuthManager::new(runner.clone(), true));
    let provider = OpenCliReadbackProvider::new(auth.clone(), runner.clone());

    let req = PublishRequest {
        account_id: AccountId::new("default").unwrap(),
        video_path: video,
        title: "AI Agent 实战拆解".to_string(),
        caption: String::new(),
        hashtags: vec![],
        visibility: None,
        idempotency_key: None,
    };

    // Case 1: Not logged in -> skips cleanly without triggering QR login!
    let rb_unauth = provider.readback(&req).await;
    assert_eq!(rb_unauth.status, "skipped_unauthenticated");
    assert!(rb_unauth.aweme_id.is_none());

    // Case 2: Simulate already-logged-in mock CLI state in runner.auth_dir(),
    // then readback queries `video list` and returns non-blocking metadata.
    let auth_dir = runner.auth_dir().expect("profile auth dir");
    fs::write(
        auth_dir.join("mock_state.json"),
        serde_json::to_vec_pretty(&json!({
            "status": "success",
            "poll_count": 2,
            "snapshot_step": 1,
            "account_name": "DouyinDemoCreator",
            "open_id": "open_demo_8801"
        }))
        .unwrap(),
    )
    .unwrap();

    let status = auth.status().await.unwrap();
    assert!(status.authenticated);

    let rb_logged_in = provider.readback(&req).await;
    assert!(
        rb_logged_in.status == "matched" || rb_logged_in.status == "not_found_yet",
        "unexpected readback status: {rb_logged_in:?}"
    );
}
