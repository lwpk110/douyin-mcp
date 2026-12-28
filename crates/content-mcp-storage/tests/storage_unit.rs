use chrono::Utc;
use content_mcp_core::{
    AuthSessionInfo, AuthSessionStatus, ContentKind, ExecutionTier, NodeCapability, NodeStatus,
    PublishTaskRecord, PublishTaskStatus,
};
use content_mcp_storage::{SqliteStorage, Storage};
use serde_json::json;

#[tokio::test]
async fn sqlite_storage_crud_and_idempotency() {
    let store = SqliteStorage::open_in_memory().unwrap();

    let tenant = store.upsert_tenant("t_demo", "Demo Tenant").await.unwrap();
    assert_eq!(tenant.tenant_id, "t_demo");

    store
        .create_api_key("t_demo", "sk-secret-key", "primary")
        .await
        .unwrap();
    assert!(store
        .verify_api_key("sk-secret-key")
        .await
        .unwrap()
        .is_some());
    assert!(store.verify_api_key("wrong").await.unwrap().is_none());

    let cap = NodeCapability {
        platforms: vec!["douyin".into()],
        supported_tiers: vec![ExecutionTier::L3BrowserDom],
        supports_headed_browser: true,
        bound_accounts: vec!["acct-1".into()],
        custom_tools: vec![],
    };
    let node = store.upsert_node("node-local", &cap).await.unwrap();
    assert_eq!(node.status, NodeStatus::Online);
    store
        .set_node_status("node-local", NodeStatus::Offline)
        .await
        .unwrap();
    assert_eq!(
        store.get_node("node-local").await.unwrap().unwrap().status,
        NodeStatus::Offline
    );

    let acct = store
        .bind_account("t_demo", "acct-1", "douyin", "node-local")
        .await
        .unwrap();
    assert_eq!(acct.node_id, "node-local");

    let now = Utc::now();
    let sess = AuthSessionInfo {
        auth_session_id: "auth-1".into(),
        tenant_id: "t_demo".into(),
        account_id: "acct-1".into(),
        platform: "douyin".into(),
        node_id: "node-local".into(),
        status: AuthSessionStatus::AwaitingUserAction,
        qr_image_base64: None,
        novnc_url: Some("https://novnc.local/session/auth-1".into()),
        message: Some("scan QR".into()),
        created_at: now,
        updated_at: now,
    };
    store.upsert_auth_session(&sess).await.unwrap();
    let loaded_sess = store
        .get_auth_session("t_demo", "auth-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded_sess.status, AuthSessionStatus::AwaitingUserAction);

    let task = PublishTaskRecord {
        task_id: "task-1".into(),
        tenant_id: "t_demo".into(),
        account_id: "acct-1".into(),
        platform: "douyin".into(),
        node_id: Some("node-local".into()),
        idempotency_key: "idem-1".into(),
        kind: ContentKind::Video,
        status: PublishTaskStatus::Queued,
        execution_tier: Some(ExecutionTier::L3BrowserDom),
        request_json: json!({"title": "demo"}),
        result_json: None,
        message: None,
        created_at: now,
        updated_at: now,
    };
    store.create_task(&task).await.unwrap();
    assert!(store
        .find_task_by_idempotency("t_demo", "idem-1")
        .await
        .unwrap()
        .is_some());

    store
        .update_task_state(
            "task-1",
            PublishTaskStatus::Succeeded,
            Some(&json!({"remote_item_id": "aweme_1"})),
            Some("done"),
        )
        .await
        .unwrap();
    let updated = store.get_task("t_demo", "task-1").await.unwrap().unwrap();
    assert_eq!(updated.status, PublishTaskStatus::Succeeded);
    assert_eq!(updated.message.as_deref(), Some("done"));
}
