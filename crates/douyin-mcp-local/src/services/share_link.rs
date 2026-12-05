use std::time::Duration;

use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::tls::ensure_rustls_provider;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedShareLink {
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extracted_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_url: Option<String>,
    pub item_id: String,
    pub resolution_method: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ShareLinkError {
    #[error("could not extract a Douyin video ID or share URL from '{0}'")]
    NotFound(String),

    #[error("HTTP resolution failed for '{url}': {reason}")]
    HttpFailed { url: String, reason: String },
}

/// Resolve either a raw `item_id`, a canonical Douyin URL (`douyin.com/video/<id>`),
/// or share copy text containing a short link (`v.douyin.com/...` or local HTTP redirect URL).
pub async fn resolve_share_link(input: &str) -> Result<ResolvedShareLink, ShareLinkError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ShareLinkError::NotFound(trimmed.to_string()));
    }

    // 1. Direct numeric item_id.
    if is_item_id(trimmed) {
        return Ok(ResolvedShareLink {
            input: trimmed.to_string(),
            extracted_url: None,
            resolved_url: None,
            item_id: trimmed.to_string(),
            resolution_method: "direct_item_id".to_string(),
        });
    }

    // 2. Extract URL from share copy text.
    let extracted_url =
        extract_first_url(trimmed).ok_or_else(|| ShareLinkError::NotFound(trimmed.to_string()))?;

    // 3. If canonical video ID is already embedded in the URL path/query, extract directly.
    if let Some(id) = extract_item_id_from_url(&extracted_url) {
        return Ok(ResolvedShareLink {
            input: trimmed.to_string(),
            extracted_url: Some(extracted_url.clone()),
            resolved_url: Some(extracted_url),
            item_id: id,
            resolution_method: "canonical_url".to_string(),
        });
    }

    // 4. Otherwise resolve redirect via non-redirecting HTTP HEAD (Policy::none()) reading Location.
    ensure_rustls_provider();
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| ShareLinkError::HttpFailed {
            url: extracted_url.clone(),
            reason: e.to_string(),
        })?;

    let mut current = extracted_url.clone();
    for hop in 0..5 {
        let mut resp =
            client
                .head(&current)
                .send()
                .await
                .map_err(|e| ShareLinkError::HttpFailed {
                    url: current.clone(),
                    reason: e.to_string(),
                })?;

        if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            resp = client
                .get(&current)
                .send()
                .await
                .map_err(|e| ShareLinkError::HttpFailed {
                    url: current.clone(),
                    reason: e.to_string(),
                })?;
        }

        if let Some(location) = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
        {
            let resolved = resolve_location_url(&current, location);
            if let Some(id) = extract_item_id_from_url(&resolved) {
                return Ok(ResolvedShareLink {
                    input: trimmed.to_string(),
                    extracted_url: Some(extracted_url),
                    resolved_url: Some(resolved),
                    item_id: id,
                    resolution_method: format!("http_head_location_hop_{}", hop + 1),
                });
            }
            current = resolved;
            continue;
        }

        break;
    }

    Err(ShareLinkError::NotFound(extracted_url))
}

fn resolve_location_url(base: &str, location: &str) -> String {
    if let Ok(base_url) = Url::parse(base) {
        if let Ok(joined) = base_url.join(location) {
            return joined.to_string();
        }
    }
    location.to_string()
}

pub fn extract_first_url(text: &str) -> Option<String> {
    for raw_token in text.split_whitespace() {
        if let Some(idx) = raw_token
            .find("https://")
            .or_else(|| raw_token.find("http://"))
        {
            let candidate = &raw_token[idx..];
            let cleaned = candidate.trim_end_matches(|c: char| {
                matches!(
                    c,
                    ',' | '.' | ';' | '!' | '?' | ')' | ']' | '，' | '。' | '！' | '？' | '、'
                )
            });
            if Url::parse(cleaned).is_ok() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

pub fn extract_item_id_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let segments: Vec<&str> = parsed.path_segments()?.collect();
    for window in segments.windows(2) {
        if matches!(window[0], "video" | "note" | "share") && is_item_id(window[1]) {
            return Some(window[1].to_string());
        }
    }
    for (k, v) in parsed.query_pairs() {
        if matches!(k.as_ref(), "item_id" | "aweme_id" | "modal_id") && is_item_id(v.as_ref()) {
            return Some(v.into_owned());
        }
    }
    None
}

fn is_item_id(s: &str) -> bool {
    s.len() >= 10 && s.len() <= 32 && s.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderValue, http::StatusCode, response::IntoResponse, routing::any, Router};
    use tokio::net::TcpListener;

    #[test]
    fn extracts_url_from_douyin_share_copy() {
        let copy =
            "4.87 复制打开抖音，看看【测试作者】的作品！ https://v.douyin.com/iRNB123/ 复制此链接";
        assert_eq!(
            extract_first_url(copy).as_deref(),
            Some("https://v.douyin.com/iRNB123/")
        );
        let canonical = "https://www.douyin.com/video/7400000000000001001?previous_page=app";
        assert_eq!(
            extract_item_id_from_url(canonical).as_deref(),
            Some("7400000000000001001")
        );
    }

    #[tokio::test]
    async fn resolves_short_link_via_non_redirecting_http_head() {
        let app = Router::new().route(
            "/short-demo",
            any(|| async {
                let mut resp = StatusCode::FOUND.into_response();
                resp.headers_mut().insert(
                    axum::http::header::LOCATION,
                    HeaderValue::from_static("https://www.douyin.com/video/7400000000000001001"),
                );
                resp
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let copy = format!("8.12 复制打开抖音 http://{addr}/short-demo 看看");
        let resolved = resolve_share_link(&copy).await.unwrap();
        assert_eq!(resolved.item_id, "7400000000000001001");
        assert!(resolved.resolution_method.starts_with("http_head_location"));
        server.abort();
    }
}
