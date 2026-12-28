use std::collections::BTreeSet;

use content_mcp_core::PluginRegistry;
use content_mcp_declarative::PluginHotReloader;
use content_mcp_recorder::{DeclarativeVerifier, NetworkRecorder, RefineOptions, Refiner};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn records_cdp_filters_static_strips_secrets_and_refines_clean_manifest() {
    let mut rec = NetworkRecorder::start("https://cms.internal");

    // Static assets MUST be filtered out.
    assert!(!rec.ingest_cdp_event(&json!({
        "method": "Network.requestWillBeSent",
        "params": {
            "requestId": "r-img",
            "type": "Image",
            "request": { "method": "GET", "url": "https://cms.internal/logo.png", "headers": {} }
        }
    })));
    assert!(!rec.ingest_cdp_event(&json!({
        "method": "Network.requestWillBeSent",
        "params": {
            "requestId": "r-js",
            "type": "XHR",
            "request": { "method": "GET", "url": "https://cms.internal/app.bundle.js", "headers": {} }
        }
    })));

    // Auth probe GET request with Cookie.
    assert!(rec.ingest_cdp_event(&json!({
        "method": "Network.requestWillBeSent",
        "params": {
            "requestId": "r-me",
            "type": "Fetch",
            "request": {
                "method": "GET",
                "url": "https://cms.internal/api/auth/me",
                "headers": {
                    "Cookie": "sessionid=TOP_SECRET_COOKIE_XYZ"
                }
            }
        }
    })));
    assert!(rec.ingest_cdp_event(&json!({
        "method": "Network.responseReceived",
        "params": {
            "requestId": "r-me",
            "response": { "status": 200, "mimeType": "application/json", "headers": {} },
            "body": "{\"authenticated\":true}"
        }
    })));

    // Publish POST request with Authorization + X-CSRF-Token.
    assert!(rec.ingest_cdp_event(&json!({
        "method": "Network.requestWillBeSent",
        "params": {
            "requestId": "r-pub",
            "type": "Fetch",
            "request": {
                "method": "POST",
                "url": "https://cms.internal/api/articles",
                "headers": {
                    "Content-Type": "application/json",
                    "Authorization": "Bearer TOP_SECRET_BEARER_TOKEN",
                    "X-CSRF-Token": "SECRET_CSRF_987654"
                },
                "postData": "{\"title\":\"Draft Title\",\"content\":\"Body text\"}"
            }
        }
    })));
    assert!(rec.ingest_cdp_event(&json!({
        "method": "Network.responseReceived",
        "params": {
            "requestId": "r-pub",
            "response": { "status": 201, "mimeType": "application/json", "headers": {} },
            "body": "{\"data\":{\"id\":\"art-42\",\"url\":\"https://cms.internal/articles/art-42\"}}"
        }
    })));

    let session = rec.stop();
    assert_eq!(session.exchanges.len(), 2);
    assert_eq!(session.session_headers.len(), 3);

    let manifest = Refiner::refine(&session, RefineOptions::new("internal-cms", "Internal CMS"));
    assert!(manifest.auth_probe.is_some());
    assert!(manifest.actions.publish.is_some());
    assert_eq!(manifest.custom_tools.len(), 1);
    assert_eq!(manifest.custom_tools[0].name, "internal_cms__publish");

    let yaml = manifest.to_yaml().unwrap();
    assert!(!yaml.contains("TOP_SECRET_COOKIE_XYZ"));
    assert!(!yaml.contains("TOP_SECRET_BEARER_TOKEN"));
    assert!(!yaml.contains("SECRET_CSRF_987654"));

    // Verify static + dry-run + leak detection passes.
    let report = DeclarativeVerifier::validate_with_dry_run(
        &manifest,
        &json!({ "title": "My Post", "content": "Hello" }),
        &session.captured_secret_values,
    );
    assert!(report.valid, "errors: {:?}", report.errors);
    assert!(!report.dry_run_requests.is_empty());

    // Save & register directly into PluginRegistry.
    let dir = tempdir().unwrap();
    let registry = PluginRegistry::new();
    let reloader = PluginHotReloader::new(dir.path().to_path_buf(), registry.clone());
    let saved = DeclarativeVerifier::save_and_register(
        &manifest,
        &reloader,
        &session.captured_secret_values,
    )
    .unwrap();
    assert!(saved.exists());
    assert!(registry.get_plugin("internal-cms").is_some());
    assert!(registry
        .find_platform_for_tool("internal_cms__publish")
        .is_some());
}

#[test]
fn har_import_filters_static_assets() {
    let mut rec = NetworkRecorder::start("https://har.example");
    let har = json!({
        "log": {
            "entries": [
                {
                    "request": { "method": "GET", "url": "https://har.example/style.css", "headers": [] },
                    "response": { "status": 200, "headers": [], "content": { "mimeType": "text/css" } }
                },
                {
                    "request": {
                        "method": "POST",
                        "url": "https://har.example/api/posts",
                        "headers": [
                            { "name": "Content-Type", "value": "application/json" },
                            { "name": "Cookie", "value": "sid=verysecretcookievalue" }
                        ],
                        "postData": { "text": "{\"title\":\"HAR Post\"}" }
                    },
                    "response": {
                        "status": 200,
                        "headers": [],
                        "content": { "mimeType": "application/json", "text": "{\"id\":\"p1\"}" }
                    }
                }
            ]
        }
    });
    let kept = rec.import_har(&har.to_string()).unwrap();
    assert_eq!(kept, 1);
    let session = rec.stop();
    let manifest = Refiner::refine(&session, RefineOptions::new("har-cms", "HAR CMS"));
    let report = DeclarativeVerifier::validate_static(&manifest, &session.captured_secret_values);
    assert!(report.valid);
    assert!(
        DeclarativeVerifier::validate_static(
            &manifest,
            &BTreeSet::from(["verysecretcookievalue".to_string()])
        )
        .valid
    );
}
