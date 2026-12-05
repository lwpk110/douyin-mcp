use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use douyin_mcp_common::{CommonError, SubscriptionTier};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

/// Authenticated subscriber context attached to incoming HTTP requests.
/// Never stores raw Bearer tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriberContext {
    pub token_id: String,
    pub tier: SubscriptionTier,
}

/// Token -> tier lookup table parsed from `--tokens` / `DOUYIN_CLOUD_TOKENS`.
#[derive(Debug, Clone, Default)]
pub struct TokenRegistry {
    entries: HashMap<String, SubscriptionTier>,
}

impl TokenRegistry {
    /// Parse `token:tier` pairs separated by commas.
    pub fn from_spec(spec: &str) -> Result<Self, CommonError> {
        let mut entries = HashMap::new();
        for raw_pair in spec.split(',') {
            let trimmed = raw_pair.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (token, tier_str) = trimmed.split_once(':').ok_or_else(|| {
                CommonError::Validation(format!(
                    "invalid token entry '{trimmed}', expected format 'token:tier'"
                ))
            })?;
            let token = token.trim();
            if token.is_empty() {
                return Err(CommonError::Validation(
                    "token in DOUYIN_CLOUD_TOKENS must not be empty".to_string(),
                ));
            }
            let tier: SubscriptionTier = tier_str.parse()?;
            entries.insert(token.to_string(), tier);
        }
        Ok(Self { entries })
    }

    /// Authenticate a raw Bearer secret and return a sanitized `SubscriberContext`.
    pub fn authenticate(&self, raw_token: &str) -> Option<SubscriberContext> {
        let tier = *self.entries.get(raw_token)?;
        Some(SubscriberContext {
            token_id: hash_token_id(raw_token),
            tier,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Compute a stable non-reversible identifier for quota and logging.
pub fn hash_token_id(raw_token: &str) -> String {
    let digest = Sha256::digest(raw_token.as_bytes());
    let mut hex = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("sub_{hex}")
}

/// Per-tier call limits for `pro_load_skill` / `prompts/get`.
#[derive(Debug, Clone, Copy)]
pub struct QuotaLimits {
    pub free: u32,
    pub pro: u32,
    pub enterprise: u32,
}

impl Default for QuotaLimits {
    fn default() -> Self {
        Self {
            free: 3,
            pro: 50,
            enterprise: 500,
        }
    }
}

impl QuotaLimits {
    pub fn limit_for(&self, tier: SubscriptionTier) -> u32 {
        match tier {
            SubscriptionTier::Free => self.free,
            SubscriptionTier::Pro => self.pro,
            SubscriptionTier::Enterprise => self.enterprise,
        }
    }
}

/// Tracks per-subscriber/per-session skill loading quota in memory.
#[derive(Debug, Clone)]
pub struct QuotaTracker {
    limits: QuotaLimits,
    usage: Arc<Mutex<HashMap<String, u32>>>,
}

impl QuotaTracker {
    pub fn new(limits: QuotaLimits) -> Self {
        Self {
            limits,
            usage: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn bucket_key(subscriber: &SubscriberContext, session_key: Option<&str>) -> String {
        match session_key {
            Some(session) if !session.is_empty() => format!("{}:{session}", subscriber.token_id),
            _ => subscriber.token_id.clone(),
        }
    }

    /// Inspect remaining quota without consuming a call.
    pub async fn status(
        &self,
        subscriber: &SubscriberContext,
        session_key: Option<&str>,
    ) -> (u32, u32) {
        let limit = self.limits.limit_for(subscriber.tier);
        let key = Self::bucket_key(subscriber, session_key);
        let used = {
            let guard = self.usage.lock().await;
            guard.get(&key).copied().unwrap_or(0)
        };
        (limit.saturating_sub(used), limit)
    }

    /// Consume one skill load call for `subscriber`, keyed by `(token_id, session_id)`.
    pub async fn consume(
        &self,
        subscriber: &SubscriberContext,
        session_key: Option<&str>,
    ) -> Result<(u32, u32), CommonError> {
        let limit = self.limits.limit_for(subscriber.tier);
        let key = Self::bucket_key(subscriber, session_key);
        let mut guard = self.usage.lock().await;
        let used = guard.entry(key).or_insert(0);
        if *used >= limit {
            return Err(CommonError::QuotaExceeded {
                tier: subscriber.tier.to_string(),
                limit,
            });
        }
        *used += 1;
        let remaining = limit.saturating_sub(*used);
        Ok((remaining, limit))
    }
}

#[derive(Serialize)]
struct AuthErrorBody {
    error: &'static str,
    message: String,
}

fn unauthorized_response(message: impl Into<String>) -> Response {
    let body = serde_json::to_string(&AuthErrorBody {
        error: "unauthorized",
        message: message.into(),
    })
    .unwrap_or_else(|_| r#"{"error":"unauthorized","message":"invalid token"}"#.to_string());
    let mut response = (StatusCode::UNAUTHORIZED, body).into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"douyin-mcp-cloud\""),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// Axum middleware enforcing `Authorization: Bearer <token>` on MCP routes.
pub async fn bearer_auth_middleware(
    State(registry): State<Arc<TokenRegistry>>,
    mut req: Request,
    next: Next,
) -> Response {
    let auth_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());

    let Some(raw_header) = auth_header else {
        return unauthorized_response("missing Authorization Bearer token");
    };

    let Some(token) = raw_header
        .strip_prefix("Bearer ")
        .or_else(|| raw_header.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return unauthorized_response("invalid Authorization header; expected Bearer <token>");
    };

    let Some(subscriber) = registry.authenticate(token) else {
        return unauthorized_response("invalid or revoked subscription token");
    };

    req.extensions_mut().insert(subscriber);
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_token_registry_handles_tiers_and_rejects_bad_input() {
        let reg = TokenRegistry::from_spec("demo-free:free, demo-pro:pro, ent-key:enterprise")
            .expect("valid token spec");
        let free = reg.authenticate("demo-free").expect("free auth");
        assert_eq!(free.tier, SubscriptionTier::Free);
        assert!(free.token_id.starts_with("sub_"));
        assert!(!free.token_id.contains("demo-free"));

        let pro = reg.authenticate("demo-pro").expect("pro auth");
        assert_eq!(pro.tier, SubscriptionTier::Pro);
        assert!(reg.authenticate("unknown").is_none());

        assert!(TokenRegistry::from_spec("missing_colon").is_err());
        assert!(TokenRegistry::from_spec("tok:gold").is_err());
    }

    #[tokio::test]
    async fn quota_tracker_enforces_limits() {
        let tracker = QuotaTracker::new(QuotaLimits {
            free: 2,
            pro: 10,
            enterprise: 100,
        });
        let sub = SubscriberContext {
            token_id: "sub_abc123".to_string(),
            tier: SubscriptionTier::Free,
        };
        assert_eq!(tracker.consume(&sub, Some("sess-1")).await.unwrap(), (1, 2));
        assert_eq!(tracker.consume(&sub, Some("sess-1")).await.unwrap(), (0, 2));
        let err = tracker.consume(&sub, Some("sess-1")).await.unwrap_err();
        assert!(matches!(err, CommonError::QuotaExceeded { limit: 2, .. }));
    }
}
