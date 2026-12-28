use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{routing::get, Router};
use chrono::Utc;
use content_mcp_core::{
    hash_api_key, redact_sensitive, resolve_legacy_tool_alias, AuthSessionInfo, AuthSessionStatus,
    ContentKind, ContentPublishRequest, ContentPublishResult, CoreError, CoreResult,
    DeclarativePackManifest, ExecutionTier, ExternalMcpManifest, ExternalMcpTransport, MediaCache,
    MediaRef, PlatformDescriptor, PlatformPlugin, PluginKind, PluginRegistry, PublishMode,
    PublishTaskStatus, SecretCipher, TierExecutor,
};
use serde_json::json;
use tempfile::tempdir;

struct FakeFallbackPlugin {
    fail_l1: bool,
    fail_l2_intervention: bool,
    calls: AtomicUsize,
}

#[async_trait]
impl PlatformPlugin for FakeFallbackPlugin {
    fn descriptor(&self) -> PlatformDescriptor {
        PlatformDescriptor {
            id: "fake".to_string(),
            display_name: "Fake".to_string(),
            kind: PluginKind::BuiltinRust,
            supported_kinds: vec![ContentKind::Video, ContentKind::Article],
            supported_tiers: vec![
                ExecutionTier::L1Official,
                ExecutionTier::L2NetworkProtocol,
                ExecutionTier::L3BrowserDom,
            ],
            supports_draft: true,
            supports_schedule: true,
            tools: vec![],
        }
    }

    async fn start_auth(
        &self,
        tenant_id: &str,
        account_id: &str,
        node_id: &str,
        auth_session_id: &str,
    ) -> CoreResult<AuthSessionInfo> {
        let now = Utc::now();
        Ok(AuthSessionInfo {
            auth_session_id: auth_session_id.to_string(),
            tenant_id: tenant_id.to_string(),
            account_id: account_id.to_string(),
            platform: "fake".to_string(),
            node_id: node_id.to_string(),
            status: AuthSessionStatus::Authenticated,
            qr_image_base64: None,
            novnc_url: None,
            message: None,
            created_at: now,
            updated_at: now,
        })
    }

    async fn auth_status(&self, auth_session_id: &str) -> CoreResult<AuthSessionInfo> {
        self.start_auth("t1", "a1", "n1", auth_session_id).await
    }

    async fn publish(
        &self,
        task_id: &str,
        tier: ExecutionTier,
        _request: &ContentPublishRequest,
    ) -> CoreResult<ContentPublishResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if tier == ExecutionTier::L1Official && self.fail_l1 {
            return Err(CoreError::TierUnavailable("no official write API".into()));
        }
        if tier == ExecutionTier::L2NetworkProtocol && self.fail_l2_intervention {
            return Err(CoreError::InterventionRequired("captcha detected".into()));
        }
        Ok(ContentPublishResult {
            task_id: task_id.to_string(),
            status: PublishTaskStatus::Succeeded,
            execution_tier: Some(tier),
            remote_item_id: Some("item-1".into()),
            remote_url: None,
            message: None,
            metadata: json!({}),
        })
    }

    async fn resume_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        Err(CoreError::NotFound(task_id.to_string()))
    }

    async fn cancel_publish(&self, task_id: &str) -> CoreResult<ContentPublishResult> {
        Err(CoreError::NotFound(task_id.to_string()))
    }
}

fn sample_request() -> ContentPublishRequest {
    ContentPublishRequest {
        tenant_id: "t1".into(),
        account_id: "acct1".into(),
        platform: "fake".into(),
        kind: ContentKind::Video,
        title: "hello".into(),
        description: "desc".into(),
        hashtags: vec!["rust".into()],
        media: vec![],
        mode: PublishMode::PublishNow,
        cover_horizontal: None,
        cover_vertical: None,
        idempotency_key: None,
        preferred_tier: None,
        extra: json!({}),
    }
}

#[tokio::test]
async fn tier_executor_degrades_l1_to_l2_and_blocks_on_intervention() {
    let p = FakeFallbackPlugin {
        fail_l1: true,
        fail_l2_intervention: false,
        calls: AtomicUsize::new(0),
    };
    let outcome = TierExecutor::execute_publish(&p, "task-1", &sample_request())
        .await
        .unwrap();
    assert_eq!(outcome.tier_used, ExecutionTier::L2NetworkProtocol);
    assert_eq!(
        outcome.attempted_tiers,
        vec![ExecutionTier::L1Official, ExecutionTier::L2NetworkProtocol]
    );

    let p_risk = FakeFallbackPlugin {
        fail_l1: true,
        fail_l2_intervention: true,
        calls: AtomicUsize::new(0),
    };
    let err = TierExecutor::execute_publish(&p_risk, "task-2", &sample_request())
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InterventionRequired(_)));
    // Must stop at L2 and NEVER fall back to L3 on captcha/risk intervention.
    assert_eq!(p_risk.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn secret_cipher_roundtrip_and_redaction() {
    let dir = tempdir().unwrap();
    let key_file = dir.path().join("master.key");
    let cipher = SecretCipher::load_or_create(&key_file).unwrap();
    let enc = cipher.encrypt(b"sessionid=secret123").unwrap();
    assert!(enc.starts_with("v1:"));
    assert!(!enc.contains("secret123"));
    let dec = cipher.decrypt(&enc).unwrap();
    assert_eq!(dec, b"sessionid=secret123");

    let reloaded = SecretCipher::load_or_create(&key_file).unwrap();
    assert_eq!(reloaded.decrypt(&enc).unwrap(), b"sessionid=secret123");

    let raw_log = "Cookie: sessionid=abc\nAuthorization: Bearer tok_12345\nurl=https://x.test?token=zzz&ok=1\n";
    let clean = redact_sensitive(raw_log);
    assert!(!clean.contains("abc"));
    assert!(!clean.contains("tok_12345"));
    assert!(!clean.contains("zzz"));
    assert!(clean.contains("ok=1"));

    assert_eq!(hash_api_key("k1"), hash_api_key("k1"));
    assert_ne!(hash_api_key("k1"), hash_api_key("k2"));
}

#[test]
fn plugin_registry_supports_declarative_and_external_manifests() {
    let reg = PluginRegistry::new();
    let yaml = r#"
pack_id: xhs-pack
version: "0.1.0"
platform: xiaohongshu
display_name: Xiaohongshu
base_url: https://creator.xiaohongshu.com
supported_kinds: [image_text, video]
endpoints:
  - name: list_notes
    method: GET
    path: /api/sns/notes
    in_page_fetch: true
"#;
    let decl = DeclarativePackManifest::from_yaml(yaml).unwrap();
    reg.register_declarative_pack(decl).unwrap();

    let ext = ExternalMcpManifest {
        plugin_id: "wechat-ext".into(),
        platform: "wechat".into(),
        display_name: "WeChat Official".into(),
        transport: ExternalMcpTransport::Stdio {
            command: "node".into(),
            args: vec!["server.js".into()],
            env_keys: vec!["WX_TOKEN".into()],
        },
        tool_prefix: Some("wx_".into()),
        supported_kinds: vec![ContentKind::Article],
        tools: vec![],
    };
    reg.register_external_mcp(ext).unwrap();

    let descs = reg.list_descriptors();
    assert_eq!(descs.len(), 2);
    assert!(resolve_legacy_tool_alias("douyin_publish_video").is_some());
}

#[tokio::test]
async fn media_cache_local_zero_copy_and_url_sha256_dedup() {
    let dir = tempdir().unwrap();
    let cache = MediaCache::new(dir.path().join("cache")).unwrap();

    let local_file = dir.path().join("video.mp4");
    std::fs::write(&local_file, b"local-video-bytes").unwrap();
    let resolved_local = cache
        .resolve(&MediaRef::LocalPath {
            path: local_file.clone(),
            content_type: Some("video/mp4".into()),
        })
        .await
        .unwrap();
    assert_eq!(resolved_local.path, local_file);
    assert!(!resolved_local.is_cached_copy);

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let app = Router::new().route(
        "/asset.mp4",
        get(move || {
            let h = Arc::clone(&hits_srv);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                "remote-video-bytes"
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}/asset.mp4");
    let r1 = cache
        .resolve(&MediaRef::Url {
            url: url.clone(),
            headers: BTreeMap::new(),
            content_type: None,
            expected_sha256: None,
        })
        .await
        .unwrap();
    assert!(r1.is_cached_copy);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Passing expected_sha256 hits cache directly with zero extra HTTP call.
    let r2 = cache
        .resolve(&MediaRef::Url {
            url,
            headers: BTreeMap::new(),
            content_type: None,
            expected_sha256: Some(r1.sha256.clone()),
        })
        .await
        .unwrap();
    assert_eq!(r2.path, r1.path);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(cache.stats().unwrap().file_count, 1);

    let removed = cache.cleanup_older_than(Duration::ZERO).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(cache.stats().unwrap().file_count, 0);
}
