use douyin_mcp_cloud::{auth::QuotaLimits, spawn_cloud_server, CloudConfig};
use douyin_mcp_common::{
    CustomPlanResponse, SkillCatalogResponse, SkillDocument, SubscriptionTier,
    ViralBreakdownAnalysis,
};
use rmcp::{
    model::{CallToolRequestParams, ClientConfig, GetPromptRequestParams},
    transport::{
        streamable_http_client::StreamableHttpClientTransportConfig, StreamableHttpClientTransport,
    },
    ServiceExt,
};
use serde_json::{json, Map, Value};

#[allow(deprecated)]
fn init_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn to_args(value: Value) -> Map<String, Value> {
    value.as_object().expect("json object").clone()
}

fn first_text(result: &rmcp::model::CallToolResult) -> &str {
    result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.as_str())
        .expect("expected text content")
}

#[tokio::test]
async fn cloud_rejects_missing_and_invalid_bearer_tokens_with_401() -> anyhow::Result<()> {
    init_crypto();
    let handle = spawn_cloud_server(CloudConfig {
        bind: "127.0.0.1:0".to_string(),
        tokens_spec: "demo-pro-key:pro,demo-free-key:free".to_string(),
        allowed_hosts: Vec::new(),
        quota_limits: QuotaLimits::default(),
    })
    .await?;

    let http = reqwest::Client::new();

    // Health endpoint is public.
    let health = http.get(&handle.health_url).send().await?;
    assert_eq!(health.status(), reqwest::StatusCode::OK);

    // Missing Authorization header -> 401.
    let missing = http
        .post(&handle.mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
        .send()
        .await?;
    assert_eq!(missing.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert!(missing.headers().contains_key("www-authenticate"));

    // Invalid Bearer token -> 401.
    let invalid = http
        .post(&handle.mcp_url)
        .bearer_auth("wrong-token")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
        .send()
        .await?;
    assert_eq!(invalid.status(), reqwest::StatusCode::UNAUTHORIZED);

    handle.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cloud_pro_and_free_tiers_enforce_skills_quota_plans_and_prompts() -> anyhow::Result<()> {
    init_crypto();
    let handle = spawn_cloud_server(CloudConfig {
        bind: "127.0.0.1:0".to_string(),
        tokens_spec: "demo-pro-key:pro,demo-free-key:free".to_string(),
        allowed_hosts: Vec::new(),
        quota_limits: QuotaLimits {
            free: 1,
            pro: 5,
            enterprise: 50,
        },
    })
    .await?;

    // Connect Pro subscriber via real Streamable HTTP MCP client.
    let pro_transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.as_str())
            .auth_header("demo-pro-key"),
    );
    let pro_client = ClientConfig::default().serve(pro_transport).await?;

    let tools = pro_client.list_all_tools().await?;
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for expected in [
        "pro_list_skills",
        "pro_load_skill",
        "pro_get_custom_plan",
        "pro_analyze_breakdown",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    let prompts = pro_client.list_all_prompts().await?;
    let prompt_names: Vec<&str> = prompts.iter().map(|p| p.name.as_str()).collect();
    assert!(prompt_names.contains(&"viral_breakdown_sop"));
    assert!(prompt_names.contains(&"account_review_sop"));
    assert!(prompt_names.contains(&"favorites_curation_sop"));

    // pro_list_skills returns catalog metadata ONLY (never dumps full SOP body).
    let list_res = pro_client
        .call_tool(CallToolRequestParams::new("pro_list_skills"))
        .await?;
    assert_ne!(list_res.is_error, Some(true));
    let raw_catalog_text = first_text(&list_res);
    assert!(!raw_catalog_text.contains("sop_markdown"));
    let catalog: SkillCatalogResponse = serde_json::from_str(raw_catalog_text)?;
    assert_eq!(catalog.subscriber_tier, SubscriptionTier::Pro);
    assert_eq!(catalog.remaining_quota, 5);
    assert_eq!(catalog.skills.len(), 4);
    assert!(
        catalog
            .skills
            .iter()
            .find(|s| s.id == "account_review_sop")
            .unwrap()
            .accessible
    );
    assert!(
        !catalog
            .skills
            .iter()
            .find(|s| s.id == "enterprise_matrix_sop")
            .unwrap()
            .accessible
    );

    // Pro user loads a Pro skill.
    let load_res = pro_client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "account_review_sop" }))),
        )
        .await?;
    assert_ne!(load_res.is_error, Some(true));
    let doc: SkillDocument = serde_json::from_str(first_text(&load_res))?;
    assert_eq!(doc.id, "account_review_sop");
    assert_eq!(doc.remaining_quota, 4);
    assert!(!doc.sop_markdown.is_empty());

    // Subsequent pro_list_skills reflects the updated remaining quota for the session.
    let list_after_load = pro_client
        .call_tool(CallToolRequestParams::new("pro_list_skills"))
        .await?;
    let catalog_after: SkillCatalogResponse = serde_json::from_str(first_text(&list_after_load))?;
    assert_eq!(catalog_after.remaining_quota, 4);

    // Pro user cannot load Enterprise skill -> structured error.
    let denied_res = pro_client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "enterprise_matrix_sop" }))),
        )
        .await?;
    assert_eq!(denied_res.is_error, Some(true));
    assert!(first_text(&denied_res).contains("tier_insufficient"));

    // Pro user can get_prompt for Pro skill.
    let prompt_res = pro_client
        .get_prompt(
            GetPromptRequestParams::new("account_review_sop")
                .with_arguments(to_args(json!({ "topic": "AI效率工具" }))),
        )
        .await?;
    assert!(!prompt_res.messages.is_empty());

    // Pro user calls custom plan & viral breakdown engine.
    let plan_res = pro_client
        .call_tool(
            CallToolRequestParams::new("pro_get_custom_plan").with_arguments(to_args(json!({
                "niche": "AI效率工具",
                "goal": "提升收藏转化率",
                "account_summary": {
                    "video_count": 5,
                    "avg_digg_count": 1200.0,
                    "avg_comment_count": 65.0,
                    "avg_share_count": 80.0,
                    "avg_collect_count": 140.0,
                    "top_themes": ["本地部署", "提示词技巧"]
                }
            }))),
        )
        .await?;
    assert_ne!(plan_res.is_error, Some(true));
    let plan: CustomPlanResponse = serde_json::from_str(first_text(&plan_res))?;
    assert_eq!(plan.subscriber_tier, SubscriptionTier::Pro);
    assert_eq!(plan.phases.len(), 3);
    assert!(!plan.hook_formulas.is_empty());

    let breakdown_res = pro_client
        .call_tool(
            CallToolRequestParams::new("pro_analyze_breakdown").with_arguments(to_args(json!({
                "transcript_text": "90% 做效率工具的朋友都忽略了这个前3秒动作！第一步先把结果甩出来，第二步给出可直接抄走的模板，第三步在评论区收集真实痛点。",
                "title": "前3秒留人实战",
                "stats": {
                    "digg_count": 1500,
                    "comment_count": 120,
                    "share_count": 210,
                    "collect_count": 380
                }
            }))),
        )
        .await?;
    assert_ne!(breakdown_res.is_error, Some(true));
    let analysis: ViralBreakdownAnalysis = serde_json::from_str(first_text(&breakdown_res))?;
    assert_eq!(analysis.five_step_breakdown.len(), 5);
    assert_eq!(analysis.reusable_opening_hooks.len(), 3);
    assert!(analysis.hook_score >= 70);

    // Connect Free subscriber: verify tier gating + quota enforcement (limit = 1).
    let free_transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(handle.mcp_url.as_str())
            .auth_header("demo-free-key"),
    );
    let free_client = ClientConfig::default().serve(free_transport).await?;

    // Free user blocked from Pro skill.
    let free_denied = free_client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "account_review_sop" }))),
        )
        .await?;
    assert_eq!(free_denied.is_error, Some(true));
    assert!(first_text(&free_denied).contains("tier_insufficient"));

    // Free user loads Free skill once (succeeds, quota -> 0).
    let free_ok = free_client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "viral_breakdown_sop" }))),
        )
        .await?;
    assert_ne!(free_ok.is_error, Some(true));

    // Second skill load hits quota_exceeded.
    let free_quota = free_client
        .call_tool(
            CallToolRequestParams::new("pro_load_skill")
                .with_arguments(to_args(json!({ "skill_id": "viral_breakdown_sop" }))),
        )
        .await?;
    assert_eq!(free_quota.is_error, Some(true));
    assert!(first_text(&free_quota).contains("quota_exceeded"));

    let _ = pro_client.cancel().await;
    let _ = free_client.cancel().await;
    handle.shutdown().await;
    Ok(())
}
