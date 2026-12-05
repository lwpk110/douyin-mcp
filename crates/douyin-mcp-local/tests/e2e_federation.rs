use std::time::Duration;

use axum::{http::HeaderValue, http::StatusCode, response::IntoResponse, routing::any, Router};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use douyin_mcp_cloud::{auth::QuotaLimits, spawn_cloud_server, CloudConfig};
use douyin_mcp_common::{
    CustomPlanResponse, SkillCatalogResponse, SkillDocument, SnapshotDiff, SnapshotRecord,
    TranscriptStatus, VideoListResult, ViralBreakdownAnalysis,
};
use rmcp::{
    model::{
        CallToolRequestParams, ClientConfig, GetPromptRequestParams, ReadResourceRequestParams,
        ResourceContents,
    },
    transport::{ConfigureCommandExt, TokioChildProcess},
    ServiceExt,
};
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;

fn local_bin() -> &'static str {
    env!("CARGO_BIN_EXE_douyin-mcp-local")
}

fn mock_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mock-douyin-open-cli")
}

fn to_args(v: Value) -> Map<String, Value> {
    v.as_object().expect("json object").clone()
}

fn first_text(res: &rmcp::model::CallToolResult) -> &str {
    res.content
        .iter()
        .find_map(|c| c.as_text())
        .map(|t| t.text.as_str())
        .expect("expected text content block")
}

#[allow(deprecated)]
fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

async fn spawn_stdio_local_client(
    args: Vec<String>,
    envs: Vec<(String, String)>,
) -> anyhow::Result<rmcp::service::RunningService<rmcp::RoleClient, ClientConfig>> {
    let cmd = tokio::process::Command::new(local_bin()).configure(|c| {
        c.args(&args);
        c.env_remove("DOUYIN_PRO_URL");
        c.env_remove("DOUYIN_PRO_TOKEN");
        c.env_remove("DOUYIN_OPEN_CLI_BIN");
        c.env_remove("DOUYIN_PROFILE");
        for (k, v) in &envs {
            c.env(k, v);
        }
    });
    let transport = TokioChildProcess::new(cmd)?;
    let client = ClientConfig::default().serve(transport).await?;
    Ok(client)
}

#[tokio::test]
async fn full_federated_stdio_main_flow() -> anyhow::Result<()> {
    init_crypto();
    let cloud = spawn_cloud_server(CloudConfig {
        bind: "127.0.0.1:0".to_string(),
        tokens_spec: "demo-pro-key:pro,demo-free-key:free".to_string(),
        allowed_hosts: Vec::new(),
        quota_limits: QuotaLimits::default(),
    })
    .await?;

    // Local mock short-link redirect server (302 Location -> canonical item_id).
    let redirect_app = Router::new().route(
        "/short-viral",
        any(|| async {
            let mut resp = StatusCode::FOUND.into_response();
            resp.headers_mut().insert(
                axum::http::header::LOCATION,
                HeaderValue::from_static("https://www.douyin.com/video/7400000000000001001"),
            );
            resp
        }),
    );
    let redirect_listener = TcpListener::bind("127.0.0.1:0").await?;
    let redirect_addr = redirect_listener.local_addr()?;
    let redirect_task = tokio::spawn(async move {
        let _ = axum::serve(redirect_listener, redirect_app).await;
    });

    let temp = tempfile::tempdir()?;
    let data_dir = temp.path().join("local-data");
    let cli_state_dir = temp.path().join("mock-cli-state");
    std::fs::create_dir_all(&cli_state_dir)?;

    let client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            data_dir.display().to_string(),
            "--cloud-url".into(),
            cloud.mcp_url.clone(),
            "--cloud-token".into(),
            "demo-pro-key".into(),
            "--no-browser".into(),
        ],
        vec![
            (
                "MOCK_CLI_STATE_DIR".into(),
                cli_state_dir.display().to_string(),
            ),
            ("MOCK_CLI_UPGRADE_WARNING".into(), "1".into()),
        ],
    )
    .await?;

    // Verify merged local + cloud tools and prompts.
    let tools = client.list_all_tools().await?;
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for expected in [
        "douyin_status",
        "douyin_auth_login",
        "douyin_auth_complete",
        "douyin_auth_logout",
        "douyin_video_list",
        "douyin_video_text",
        "douyin_user_favorites",
        "douyin_resolve_share_link",
        "douyin_video_breakdown",
        "douyin_snapshot_capture",
        "douyin_snapshot_diff",
        "pro_list_skills",
        "pro_load_skill",
        "pro_get_custom_plan",
        "pro_analyze_breakdown",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    let prompts = client.list_all_prompts().await?;
    let prompt_names: Vec<&str> = prompts.iter().map(|p| p.name.as_str()).collect();
    assert!(prompt_names.contains(&"viral_breakdown_sop"));
    assert!(prompt_names.contains(&"account_review_sop"));

    // Verify resources: douyin://capabilities.
    let resources = client.list_all_resources().await?;
    assert!(resources.iter().any(|r| r.uri == "douyin://capabilities"));
    assert!(resources
        .iter()
        .any(|r| r.uri == "douyin://snapshots/latest"));
    let cap_res = client
        .read_resource(ReadResourceRequestParams::new("douyin://capabilities"))
        .await?;
    let cap_text = match &cap_res.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text,
        _ => panic!("expected text resource"),
    };
    let cap_json: Value = serde_json::from_str(cap_text)?;
    assert_eq!(cap_json["capabilities"]["cli_version"], "1.0.12");
    assert_eq!(cap_json["federation"]["connected"], true);

    // 1. douyin_status: sanitized, no raw token leakage.
    let status_res = client
        .call_tool(CallToolRequestParams::new("douyin_status"))
        .await?;
    let status_text = first_text(&status_res);
    assert!(!status_text.contains("mock_secret_access_token_never_leak"));
    assert!(!status_text.contains("mock_secret_refresh_token_never_leak"));
    assert!(!status_text.contains("demo-pro-key"));
    let status_json: Value = serde_json::from_str(status_text)?;
    assert_eq!(status_json["cli_version"], "1.0.12");
    assert_eq!(
        status_json["credential_storage"],
        "os_native_encrypted_store"
    );
    assert_eq!(status_json["federation"]["connected"], true);
    assert_eq!(status_json["auth"]["authenticated"], false);
    assert_eq!(
        status_json["auth"]["credential_status"],
        "credentials_missing"
    );
    assert_eq!(status_json["auth"]["reauthorization_required"], true);

    // 2. douyin_auth_login -> PNG ImageContent + live ephemeral HTTP QR page -> complete -> shutdown.
    let login_res = client
        .call_tool(CallToolRequestParams::new("douyin_auth_login"))
        .await?;
    assert_ne!(login_res.is_error, Some(true));
    let image_block = login_res
        .content
        .iter()
        .find_map(|c| c.as_image())
        .expect("expected ImageContent PNG block");
    assert_eq!(image_block.mime_type, "image/png");
    let decoded_png = STANDARD.decode(&image_block.data)?;
    assert!(decoded_png.starts_with(b"\x89PNG\r\n\x1a\n"));

    let login_meta: Value = serde_json::from_str(first_text(&login_res))?;
    assert_eq!(login_meta["status"], "pending");
    let qr_url = login_meta["qr_url"].as_str().expect("qr_url").to_string();
    assert!(login_meta["official_guide_url"].as_str().is_some());

    let http = reqwest::Client::new();
    let html_resp = http.get(&qr_url).send().await?;
    assert_eq!(html_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        html_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let html_body = html_resp.text().await?;
    assert!(html_body.contains("qr.png"));

    let png_resp = http.get(format!("{qr_url}/qr.png")).send().await?;
    assert_eq!(png_resp.status(), reqwest::StatusCode::OK);
    assert!(png_resp.bytes().await?.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Wrong nonce returns 404.
    let base_prefix = qr_url.rsplit_once('/').unwrap().0;
    let bad_nonce_resp = http
        .get(format!("{base_prefix}/wrongnonce123"))
        .send()
        .await?;
    assert_eq!(bad_nonce_resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Trigger mock completion & call douyin_auth_complete.
    std::fs::write(cli_state_dir.join("complete.flag"), b"1")?;
    let complete_res = client
        .call_tool(CallToolRequestParams::new("douyin_auth_complete"))
        .await?;
    let complete_json: Value = serde_json::from_str(first_text(&complete_res))?;
    assert_eq!(complete_json["authenticated"], true);
    assert_eq!(complete_json["status"], "success");

    // Ephemeral QR HTTP server must shut down automatically after completion.
    let mut server_stopped = false;
    for _ in 0..20 {
        if http.get(&qr_url).send().await.is_err() {
            server_stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        server_stopped,
        "ephemeral QR HTTP server should shut down after login completion"
    );

    // Calling douyin_auth_login while already authenticated returns success without spawning QR server.
    let login_again = client
        .call_tool(CallToolRequestParams::new("douyin_auth_login"))
        .await?;
    assert!(login_again.content.iter().all(|c| c.as_image().is_none()));
    let login_again_json: Value = serde_json::from_str(first_text(&login_again))?;
    assert_eq!(login_again_json["authenticated"], true);

    // Verify douyin_status against strict 1.0.12 authenticated output (and secret stripping).
    let authed_status_res = client
        .call_tool(CallToolRequestParams::new("douyin_status"))
        .await?;
    let authed_status_text = first_text(&authed_status_res);
    assert!(!authed_status_text.contains("mock_secret_access_token_never_leak"));
    assert!(!authed_status_text.contains("mock_secret_refresh_token_never_leak"));
    let authed_status_json: Value = serde_json::from_str(authed_status_text)?;
    assert_eq!(authed_status_json["auth"]["authenticated"], true);
    assert_eq!(authed_status_json["auth"]["status"], "valid");
    assert_eq!(authed_status_json["auth"]["credential_status"], "valid");
    assert_eq!(
        authed_status_json["auth"]["reauthorization_required"],
        false
    );
    assert!(
        authed_status_json["auth"]["requested_scopes_count"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert_eq!(authed_status_json["auth"]["open_id"], "open_demo_8801");

    // 3. douyin_video_list (ISO-8601 + Unix seconds -> milliseconds, nested ItemInfo, FilterReason, Cursor -> --max-time).
    let list_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_list").with_arguments(to_args(json!({
                "min_time": "2026-01-01T00:00:00Z",
                "max_time": 1767500000,
                "count": 10
            }))),
        )
        .await?;
    assert_ne!(list_res.is_error, Some(true));
    let video_list: VideoListResult = serde_json::from_str(first_text(&list_res))?;
    assert_eq!(video_list.items.len(), 2);
    assert_eq!(video_list.items[0].aweme_id, "7400000000000001001");
    assert_eq!(
        video_list.items[0].share_url.as_deref(),
        Some("https://www.douyin.com/video/7400000000000001001")
    );
    assert_eq!(video_list.items[0].stats.digg_count, 1200);
    assert_eq!(video_list.cursor.as_deref(), Some("1767225600000"));
    assert!(video_list.has_more);
    assert_eq!(video_list.filtered_count, 1);
    assert_eq!(
        video_list
            .filtered_reasons
            .get("7400000000000001099")
            .map(String::as_str),
        Some("private_or_self_visible_only")
    );
    assert_eq!(
        video_list.log_id.as_deref(),
        Some("mock_log_video_list_001")
    );

    // Paginate video_list using previous Cursor -> --max-time.
    let list_page2_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_list").with_arguments(to_args(json!({
                "cursor": video_list.cursor.as_deref().unwrap(),
                "count": 10
            }))),
        )
        .await?;
    assert_ne!(list_page2_res.is_error, Some(true));
    let video_list_page2: VideoListResult = serde_json::from_str(first_text(&list_page2_res))?;
    assert_eq!(video_list_page2.items.len(), 1);
    assert_eq!(video_list_page2.items[0].aweme_id, "7400000000000001000");
    assert!(!video_list_page2.has_more);

    // 3b. douyin_user_favorites (ISO-8601 -> microseconds, nested ItemInfo, FilterReason map, Cursor -> --max-time).
    let fav_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_user_favorites").with_arguments(to_args(json!({
                "min_time": "2026-01-01T00:00:00Z",
                "count": 10
            }))),
        )
        .await?;
    assert_ne!(fav_res.is_error, Some(true));
    let favs: VideoListResult = serde_json::from_str(first_text(&fav_res))?;
    assert_eq!(favs.items.len(), 1);
    assert_eq!(favs.items[0].aweme_id, "7400000000000002001");
    assert_eq!(favs.items[0].desc, "高收藏知识拆解示例");
    assert_eq!(
        favs.items[0].share_url.as_deref(),
        Some("https://www.douyin.com/video/7400000000000002001")
    );
    assert_eq!(favs.items[0].stats.digg_count, 3200);
    assert_eq!(favs.items[0].stats.comment_count, 190);
    assert_eq!(favs.items[0].stats.share_count, 410);
    assert_eq!(favs.items[0].stats.collect_count, 980);
    assert_eq!(favs.filtered_count, 1);
    assert_eq!(
        favs.filtered_reasons
            .get("7400000000000002002")
            .map(String::as_str),
        Some("private_or_unavailable")
    );
    assert_eq!(favs.cursor.as_deref(), Some("1767200000000000"));
    assert!(favs.has_more);

    let fav_page2_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_user_favorites").with_arguments(to_args(json!({
                "cursor": favs.cursor.as_deref().unwrap(),
                "count": 10
            }))),
        )
        .await?;
    assert_ne!(fav_page2_res.is_error, Some(true));
    let favs_page2: VideoListResult = serde_json::from_str(first_text(&fav_page2_res))?;
    assert_eq!(favs_page2.items.len(), 1);
    assert_eq!(favs_page2.items[0].aweme_id, "7400000000000002000");
    assert!(!favs_page2.has_more);

    // 4. douyin_resolve_share_link & douyin_video_breakdown.
    let share_copy = format!("6.42 复制打开抖音 http://{redirect_addr}/short-viral 看看");
    let resolve_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_resolve_share_link")
                .with_arguments(to_args(json!({ "input": share_copy }))),
        )
        .await?;
    let resolve_json: Value = serde_json::from_str(first_text(&resolve_res))?;
    assert_eq!(resolve_json["item_id"], "7400000000000001001");

    let breakdown_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_breakdown")
                .with_arguments(to_args(json!({ "input": share_copy }))),
        )
        .await?;
    let breakdown_json: Value = serde_json::from_str(first_text(&breakdown_res))?;
    assert_eq!(breakdown_json["transcript_status"], "available");
    let spoken_text = breakdown_json["spoken_text"]
        .as_str()
        .expect("spoken_text")
        .to_string();
    assert!(!spoken_text.contains("https://"));
    assert_eq!(breakdown_json["frame_urls"].as_array().unwrap().len(), 2);
    assert!(breakdown_json["effective_char_count"].as_u64().unwrap() > 20);

    // Missing transcript (28001007) fallback (exit(1) with structured JSON envelope must NOT fail tool).
    let missing_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_breakdown")
                .with_arguments(to_args(json!({ "input": "7400000000000009999" }))),
        )
        .await?;
    assert_ne!(missing_res.is_error, Some(true));
    let missing_json: Value = serde_json::from_str(first_text(&missing_res))?;
    assert_eq!(
        serde_json::from_value::<TranscriptStatus>(missing_json["transcript_status"].clone())?,
        TranscriptStatus::Missing
    );
    assert_eq!(missing_json["err_no"], 28001007);
    assert_eq!(missing_json["err_msg"], "item_id not available");
    assert_eq!(missing_json["log_id"], "mock_log_missing_28001007");

    // Self-only restricted transcript (28001007 "只能查自己的视频") via both breakdown and douyin_video_text.
    let restricted_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_breakdown")
                .with_arguments(to_args(json!({ "input": "7400000000000008888" }))),
        )
        .await?;
    assert_ne!(restricted_res.is_error, Some(true));
    let restricted_json: Value = serde_json::from_str(first_text(&restricted_res))?;
    assert_eq!(
        serde_json::from_value::<TranscriptStatus>(restricted_json["transcript_status"].clone())?,
        TranscriptStatus::Restricted
    );
    assert_eq!(restricted_json["err_no"], 28001007);
    assert_eq!(restricted_json["err_msg"], "只能查自己的视频");
    assert_eq!(restricted_json["log_id"], "mock_log_restricted_28001007");

    let text_restricted_res = client
        .call_tool(
            CallToolRequestParams::new("douyin_video_text")
                .with_arguments(to_args(json!({ "item_id": "7400000000000008888" }))),
        )
        .await?;
    assert_ne!(text_restricted_res.is_error, Some(true));
    let text_restricted_json: Value = serde_json::from_str(first_text(&text_restricted_res))?;
    assert_eq!(text_restricted_json["transcript_status"], "restricted");
    assert_eq!(text_restricted_json["err_no"], 28001007);
    assert_eq!(text_restricted_json["err_msg"], "只能查自己的视频");
    assert_eq!(
        text_restricted_json["log_id"],
        "mock_log_restricted_28001007"
    );

    // 5. douyin_snapshot_capture x2 + douyin_snapshot_diff.
    let snap1_res = client
        .call_tool(CallToolRequestParams::new("douyin_snapshot_capture"))
        .await?;
    let snap1: SnapshotRecord = serde_json::from_str(first_text(&snap1_res))?;
    assert_eq!(snap1.video_count, 2);

    std::fs::write(cli_state_dir.join("snapshot_step2.flag"), b"1")?;
    let snap2_res = client
        .call_tool(CallToolRequestParams::new("douyin_snapshot_capture"))
        .await?;
    let snap2: SnapshotRecord = serde_json::from_str(first_text(&snap2_res))?;
    assert_eq!(snap2.video_count, 3);

    let diff_res = client
        .call_tool(CallToolRequestParams::new("douyin_snapshot_diff"))
        .await?;
    let diff: SnapshotDiff = serde_json::from_str(first_text(&diff_res))?;
    assert_eq!(diff.new_video_count, 1);
    assert!(diff.surging_video_count >= 1);
    assert!(diff.total_digg_delta > 0);

    // Verify douyin://snapshots/latest resource & zero tokens persisted on disk.
    let latest_res = client
        .read_resource(ReadResourceRequestParams::new("douyin://snapshots/latest"))
        .await?;
    let latest_text = match &latest_res.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text,
        _ => panic!("expected text resource"),
    };
    assert!(latest_text.contains(&snap2.snapshot_id));
    let snap_disk = std::fs::read_to_string(data_dir.join("snapshots").join("latest.json"))?;
    assert!(!snap_disk.contains("access_token"));
    assert!(!snap_disk.contains("demo-pro-key"));

    // 6. Federated cloud tools & prompts via douyin-mcp-local.
    let pro_list = client
        .call_tool(CallToolRequestParams::new("pro_list_skills"))
        .await?;
    let catalog: SkillCatalogResponse = serde_json::from_str(first_text(&pro_list))?;
    assert_eq!(
        catalog.subscriber_tier,
        douyin_mcp_common::SubscriptionTier::Pro
    );

    let pro_skill = client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "account_review_sop" }))),
        )
        .await?;
    let doc: SkillDocument = serde_json::from_str(first_text(&pro_skill))?;
    assert_eq!(doc.id, "account_review_sop");

    let pro_plan = client
        .call_tool(
            CallToolRequestParams::new("pro_get_custom_plan").with_arguments(to_args(json!({
                "niche": "AI效率工具",
                "goal": "提升收藏转化",
                "account_summary": {
                    "video_count": 3,
                    "avg_digg_count": 820.0,
                    "avg_comment_count": 64.0,
                    "avg_share_count": 110.0,
                    "avg_collect_count": 228.0,
                    "top_themes": ["AI工作流", "本地部署"]
                }
            }))),
        )
        .await?;
    let plan: CustomPlanResponse = serde_json::from_str(first_text(&pro_plan))?;
    assert_eq!(plan.phases.len(), 3);

    let pro_analysis = client
        .call_tool(
            CallToolRequestParams::new("pro_analyze_breakdown").with_arguments(to_args(json!({
                "transcript_text": spoken_text,
                "title": "前3秒钩子实战",
                "stats": {
                    "digg_count": 1500,
                    "comment_count": 120,
                    "share_count": 210,
                    "collect_count": 380
                }
            }))),
        )
        .await?;
    let analysis: ViralBreakdownAnalysis = serde_json::from_str(first_text(&pro_analysis))?;
    assert_eq!(analysis.five_step_breakdown.len(), 5);

    let remote_prompt = client
        .get_prompt(GetPromptRequestParams::new("viral_breakdown_sop"))
        .await?;
    assert!(!remote_prompt.messages.is_empty());

    let _ = client.cancel().await;
    redirect_task.abort();
    cloud.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn graceful_degradation_when_cloud_unreachable_or_unauthorized() -> anyhow::Result<()> {
    init_crypto();
    let temp = tempfile::tempdir()?;

    // Grab an unused local port that refuses connections.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await?;
    let closed_addr = closed_listener.local_addr()?;
    drop(closed_listener);

    let start = std::time::Instant::now();
    let offline_client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            temp.path().join("offline-data").display().to_string(),
            "--cloud-url".into(),
            format!("http://{closed_addr}/mcp"),
            "--cloud-token".into(),
            "demo-pro-key".into(),
            "--cloud-timeout-ms".into(),
            "800".into(),
            "--no-browser".into(),
        ],
        vec![(
            "MOCK_CLI_STATE_DIR".into(),
            temp.path().join("offline-cli").display().to_string(),
        )],
    )
    .await?;
    assert!(start.elapsed() < Duration::from_secs(3));

    let offline_tools = offline_client.list_all_tools().await?;
    assert!(offline_tools.iter().any(|t| t.name == "douyin_video_list"));
    assert!(offline_tools.iter().all(|t| !t.name.starts_with("pro_")));

    let video_res = offline_client
        .call_tool(CallToolRequestParams::new("douyin_video_list"))
        .await?;
    assert_ne!(video_res.is_error, Some(true));
    let _ = offline_client.cancel().await;

    // Case B: live cloud server rejecting invalid token with 401.
    let cloud = spawn_cloud_server(CloudConfig {
        bind: "127.0.0.1:0".to_string(),
        tokens_spec: "demo-pro-key:pro".to_string(),
        allowed_hosts: Vec::new(),
        quota_limits: QuotaLimits::default(),
    })
    .await?;

    let unauth_client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            temp.path().join("unauth-data").display().to_string(),
            "--cloud-url".into(),
            cloud.mcp_url.clone(),
            "--cloud-token".into(),
            "invalid-token".into(),
            "--no-browser".into(),
        ],
        vec![(
            "MOCK_CLI_STATE_DIR".into(),
            temp.path().join("unauth-cli").display().to_string(),
        )],
    )
    .await?;

    let unauth_tools = unauth_client.list_all_tools().await?;
    assert!(unauth_tools.iter().any(|t| t.name == "douyin_status"));
    assert!(unauth_tools.iter().all(|t| !t.name.starts_with("pro_")));

    let status_res = unauth_client
        .call_tool(CallToolRequestParams::new("douyin_status"))
        .await?;
    let status_json: Value = serde_json::from_str(first_text(&status_res))?;
    assert_eq!(status_json["federation"]["connected"], false);

    let _ = unauth_client.cancel().await;
    cloud.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn read_only_and_profile_flags_enforce_boundaries() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let ro_client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            temp.path().join("ro-data").display().to_string(),
            "--profile".into(),
            "creator-a".into(),
            "--read-only".into(),
            "--no-browser".into(),
        ],
        vec![("MOCK_CLI_ENABLE_WRITE".into(), "1".into())],
    )
    .await?;

    let ro_tools = ro_client.list_all_tools().await?;
    assert!(ro_tools.iter().all(|t| t.name != "douyin_write_action"));
    assert!(ro_tools.iter().all(|t| t.name != "douyin_auth_logout"));
    assert!(
        ro_tools
            .iter()
            .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)),
        "all tools advertised in --read-only mode should have read_only_hint = Some(true)"
    );

    // Calling a hidden write tool directly must be rejected.
    let rejected = ro_client
        .call_tool(CallToolRequestParams::new("douyin_auth_logout"))
        .await;
    assert!(rejected.is_err());

    let status_res = ro_client
        .call_tool(CallToolRequestParams::new("douyin_status"))
        .await?;
    let status_json: Value = serde_json::from_str(first_text(&status_res))?;
    assert_eq!(status_json["read_only"], true);
    assert_eq!(status_json["profile"], "creator-a");
    assert_eq!(status_json["credential_storage"], "profile_auth_dir");
    assert!(status_json["profile_warning"].as_str().is_some());
    assert!(temp
        .path()
        .join("ro-data")
        .join("profiles")
        .join("creator-a")
        .join("auth")
        .is_dir());
    let _ = ro_client.cancel().await;

    // Without --read-only and with MOCK_CLI_ENABLE_WRITE=1, douyin_write_action works via preview -> execute.
    let rw_client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            temp.path().join("rw-data").display().to_string(),
            "--no-browser".into(),
        ],
        vec![
            ("MOCK_CLI_ENABLE_WRITE".into(), "1".into()),
            (
                "MOCK_CLI_STATE_DIR".into(),
                temp.path().join("rw-cli").display().to_string(),
            ),
        ],
    )
    .await?;

    let rw_tools = rw_client.list_all_tools().await?;
    assert!(rw_tools.iter().any(|t| t.name == "douyin_write_action"));

    let preview_res = rw_client
        .call_tool(
            CallToolRequestParams::new("douyin_write_action").with_arguments(to_args(json!({
                "command": ["publish", "create"],
                "payload": { "title": "测试UTF8标题" },
                "mode": "preview"
            }))),
        )
        .await?;
    let preview_json: Value = serde_json::from_str(first_text(&preview_res))?;
    assert_eq!(preview_json["status"], "preview");
    let token = preview_json["confirm_token"]
        .as_str()
        .expect("confirm_token")
        .to_string();

    let exec_res = rw_client
        .call_tool(
            CallToolRequestParams::new("douyin_write_action").with_arguments(to_args(json!({
                "command": ["publish", "create"],
                "payload": { "title": "测试UTF8标题" },
                "mode": "execute",
                "confirm_token": token
            }))),
        )
        .await?;
    let exec_json: Value = serde_json::from_str(first_text(&exec_res))?;
    assert_eq!(exec_json["executed"], true);
    assert_eq!(exec_json["result"]["data"]["echo_title"], "测试UTF8标题");

    let _ = rw_client.cancel().await;
    Ok(())
}

#[tokio::test]
async fn background_auth_poller_auto_completes_and_shuts_down_http_server() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let cli_state_dir = temp.path().join("auto-poll-cli");
    std::fs::create_dir_all(&cli_state_dir)?;

    let client = spawn_stdio_local_client(
        vec![
            "--cli-path".into(),
            mock_cli_bin().into(),
            "--data-dir".into(),
            temp.path().join("auto-poll-data").display().to_string(),
            "--no-browser".into(),
        ],
        vec![
            (
                "MOCK_CLI_STATE_DIR".into(),
                cli_state_dir.display().to_string(),
            ),
            ("MOCK_CLI_RETRY_AFTER_SECS".into(), "0.2".into()),
            ("MOCK_CLI_AUTO_COMPLETE_AFTER".into(), "2".into()),
        ],
    )
    .await?;

    let login_res = client
        .call_tool(CallToolRequestParams::new("douyin_auth_login"))
        .await?;
    let login_meta: Value = serde_json::from_str(first_text(&login_res))?;
    let qr_url = login_meta["qr_url"].as_str().expect("qr_url").to_string();

    let http = reqwest::Client::new();
    let initial = http.get(&qr_url).send().await?;
    assert_eq!(initial.status(), reqwest::StatusCode::OK);

    // Wait for background poller (2 x ~200ms) to detect completion and shut down server.
    let mut shut_down = false;
    for _ in 0..30 {
        if http.get(&qr_url).send().await.is_err() {
            shut_down = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        shut_down,
        "background poller should auto-stop QR HTTP server"
    );

    let status_res = client
        .call_tool(CallToolRequestParams::new("douyin_status"))
        .await?;
    let status_json: Value = serde_json::from_str(first_text(&status_res))?;
    assert_eq!(status_json["auth"]["authenticated"], true);
    assert_eq!(status_json["auth"]["status"], "valid");
    assert_eq!(status_json["auth"]["credential_status"], "valid");
    assert_eq!(status_json["auth"]["reauthorization_required"], false);
    assert!(
        status_json["auth"]["requested_scopes_count"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    let _ = client.cancel().await;
    Ok(())
}

#[tokio::test]
async fn mock_cli_enforces_strict_1_0_12_protocol() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let cli_state_dir = temp.path().join("strict-cli-state");
    std::fs::create_dir_all(&cli_state_dir)?;

    let status_out = tokio::process::Command::new(mock_cli_bin())
        .args(["auth", "status"])
        .env("MOCK_CLI_STATE_DIR", &cli_state_dir)
        .env_remove("DOUYIN_OPEN_CLI_AUTH_DIR")
        .output()
        .await?;
    assert_eq!(status_out.status.code(), Some(0));
    let status_json: Value = serde_json::from_slice(&status_out.stdout)?;
    assert_eq!(status_json["ok"], true);
    assert_eq!(status_json["meta"]["schema_version"], "1");
    assert!(status_json.get("err_no").is_none());
    assert!(status_json.get("err_msg").is_none());
    assert!(status_json.get("log_id").is_none());
    let data = status_json["data"].as_object().expect("auth status data");
    assert!(data.get("status").is_none());
    assert!(data.get("authenticated").is_none());
    assert!(data.get("account_name").is_none());
    assert_eq!(data["logged_in"], false);
    assert_eq!(data["credential_status"], "credentials_missing");
    assert_eq!(data["reauthorization_required"], true);
    assert_eq!(data["open_id"], "");
    assert_eq!(data["expires_at"], "");
    assert!(data["missing_scopes"].is_array());
    assert!(data["requested_scopes"].is_array());

    for (video_id, expected_msg, expected_log_id) in [
        (
            "7400000000000009999",
            "item_id not available",
            "mock_log_missing_28001007",
        ),
        (
            "7400000000000008888",
            "只能查自己的视频",
            "mock_log_restricted_28001007",
        ),
    ] {
        let out = tokio::process::Command::new(mock_cli_bin())
            .args(["video", "text", "--video-id", video_id])
            .env("MOCK_CLI_STATE_DIR", &cli_state_dir)
            .env_remove("DOUYIN_OPEN_CLI_AUTH_DIR")
            .output()
            .await?;
        assert_eq!(
            out.status.code(),
            Some(1),
            "28001007 for {video_id} must exit with code 1"
        );
        let err_json: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(err_json["ok"], false);
        assert_eq!(err_json["data"]["err_no"], 28001007);
        assert_eq!(err_json["data"]["err_msg"], expected_msg);
        assert_eq!(err_json["data"]["log_id"], expected_log_id);
        assert_eq!(err_json["error"]["code"], "OPENAPI_ERROR");
        assert_eq!(err_json["error"]["message"], expected_msg);
        assert_eq!(err_json["error"]["retryable"], false);
        assert_eq!(err_json["error"]["http_status"], 400);
        assert_eq!(err_json["error"]["log_id"], expected_log_id);
        assert_eq!(err_json["meta"]["schema_version"], "1");
    }

    Ok(())
}
