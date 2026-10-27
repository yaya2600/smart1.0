//! REST API authentication, authorization, and rate-limiting.

mod auth_failure;
mod authorization;
mod key;
mod rate_limit;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use subtle::ConstantTimeEq;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use red_cell_common::config::{OperatorRole, Profile};
use serde::Serialize;
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::{debug, instrument};
use utoipa::ToSchema;

use crate::ai::run::AiRuntime;
use crate::auth::AuthService;
use crate::rbac::session_token;

use super::session::SessionCredential;

use super::errors::json_error_response;

use auth_failure::AuthFailureTracker;
use key::{API_KEY_HASH_SECRET_SIZE, ApiKeyDigest, generate_key_hash_secret, hash_api_key};
use rate_limit::{
    RATE_LIMIT_WINDOW, RateLimitSubject, RateLimitWindow, prune_expired_rate_limit_windows,
    rate_limit_subject_for_failed_auth,
};

// Re-export items used by sibling modules within `api`.
pub use authorization::{
    AdminApiAccess, ApiPermissionGuard, ListenerManagementApiAccess, ReadApiAccess,
    TaskAgentApiAccess,
};
pub(crate) use key::{API_KEY_HEADER, extract_api_key};
pub use rate_limit::ApiRateLimit;
#[cfg(test)]
pub(crate) const MAX_FAILED_API_AUTH_ATTEMPTS: u32 = auth_failure::MAX_FAILED_API_AUTH_ATTEMPTS;

/// How the caller authenticated to the REST API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// Authenticated via a static API key in the `X-API-Key` header.
    ApiKey,
    /// Authenticated via an operator session token issued by `POST /auth/login`.
    ///
    /// Let the React/Tauri master UI reuse the same RBAC machinery as the CLI
    /// client without shipping a long-lived API key inside the desktop bundle.
    SessionToken,
}

/// Authenticated REST API identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiIdentity {
    /// Stable key identifier from the profile.
    pub key_id: String,
    /// RBAC role granted to the key.
    pub role: OperatorRole,
    /// How this identity was authenticated.
    pub auth_method: AuthMethod,
}

/// Shared REST API authentication and rate-limiting runtime state.
#[derive(Debug, Clone)]
pub struct ApiRuntime {
    key_hash_secret: Arc<[u8; API_KEY_HASH_SECRET_SIZE]>,
    /// Stored as a flat list so lookup can always visit every entry, enabling
    /// constant-time comparison via [`subtle::ConstantTimeEq`].
    keys: Arc<Vec<(ApiKeyDigest, ApiIdentity)>>,
    rate_limit: ApiRateLimit,
    windows: Arc<Mutex<BTreeMap<RateLimitSubject, RateLimitWindow>>>,
    auth_failure_tracker: AuthFailureTracker,
    /// 操作员会话注册表（可选）。
    ///
    /// REST 中间件只能拿到 `ApiRuntime` 作为状态（见 [`crate::api::api_routes`]
    /// 的 `route_layer`），因此把 `AuthService` 收进这里，让 `/api/v1` 既能用
    /// 静态 API key，也能用 `POST /auth/login` 签发的 session token。
    /// 未注入时 session token 路径直接视为无凭证，行为与历史版本一致。
    auth_service: Option<AuthService>,
    /// teamserver 内置 AI 运行时。
    ///
    /// 从 profile 构造一次，之后由 /api/v1/ai/* 与 /mcp 共用；
    /// 未配置 i 块时是禁用态，不影响 C2 核心功能。
    ai: Arc<AiRuntime>,
}

impl ApiRuntime {
    /// Build REST API runtime state from a validated profile.
    ///
    /// # Errors
    ///
    /// Returns an error if the OS random-number generator is unavailable when
    /// generating the HMAC secret used to hash API keys.
    pub fn from_profile(profile: &Profile) -> Result<Self, crate::TeamserverError> {
        Self::from_profile_with_database(profile, None)
    }

    /// 与 [`Self::from_profile`] 相同，但可绑定 teamserver 数据库。
    ///
    /// 绑定后内置 AI 会把对话历史按 `session_id` 写入 SQLite，重启 teamserver
    /// 仍能恢复上下文；不绑定（测试、纯内存场景）时保持旧的内存行为。
    pub fn from_profile_with_database(
        profile: &Profile,
        database: Option<&crate::database::Database>,
    ) -> Result<Self, crate::TeamserverError> {
        let key_hash_secret = Arc::new(generate_key_hash_secret()?);
        let (keys, requests_per_minute) = profile
            .api
            .as_ref()
            .map(|config| {
                let keys = config
                    .keys
                    .iter()
                    .map(|(name, key)| {
                        (
                            hash_api_key(&key_hash_secret, &key.value),
                            ApiIdentity {
                                key_id: name.clone(),
                                role: key.role,
                                auth_method: AuthMethod::ApiKey,
                            },
                        )
                    })
                    .collect::<Vec<_>>();

                (keys, config.rate_limit_per_minute)
            })
            .unwrap_or_else(|| (Vec::new(), 0));

        Ok(Self {
            key_hash_secret,
            keys: Arc::new(keys),
            rate_limit: ApiRateLimit { requests_per_minute },
            windows: Arc::new(Mutex::new(BTreeMap::new())),
            auth_failure_tracker: AuthFailureTracker::new(),
            auth_service: None,
            ai: Arc::new(match database {
                Some(database) => AiRuntime::from_profile(profile)?.with_database(database),
                None => AiRuntime::from_profile(profile)?,
            }),
        })
    }

    /// 注入操作员会话注册表，启用 REST 侧的 session token 认证。
    ///
    /// 生产路径由 [`crate::app::router::build_router`] 调用；测试里可按需注入
    /// 以验证过期 token、角色继承等场景。
    #[must_use]
    pub fn with_auth_service(mut self, auth: AuthService) -> Self {
        self.auth_service = Some(auth);
        self
    }

    /// 返回已注入的操作员会话注册表（若有）。
    #[must_use]
    pub fn auth_service(&self) -> Option<&AuthService> {
        self.auth_service.as_ref()
    }

    /// 返回内置 AI 运行时。
    #[must_use]
    pub fn ai_runtime(&self) -> &Arc<AiRuntime> {
        &self.ai
    }

    /// Return whether protected API routes are enabled.
    #[must_use]
    pub fn enabled(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Return the configured rate-limit policy, if any.
    #[must_use]
    pub fn rate_limit(&self) -> ApiRateLimit {
        self.rate_limit
    }

    /// Authenticate a request against static API keys, then against operator
    /// session tokens.
    ///
    /// `auth` is the operator session registry; it is only consulted when the
    /// request did not present a valid static API key, so the API-key path keeps
    /// its existing timing profile. A session token is honoured only after an
    /// explicit expiry check (see [`ApiRuntime::identity_for_session`]) because
    /// [`AuthService::session_for_token`] does not validate expiry itself.
    async fn authenticate(
        &self,
        headers: &HeaderMap,
        client_ip: Option<IpAddr>,
    ) -> Result<ApiIdentity, ApiAuthError> {
        // Block IPs that have exceeded the failed-auth threshold before performing
        // any HMAC work. This prevents brute-forcing the key store at HMAC throughput.
        if let Some(ip) = client_ip {
            if !self.auth_failure_tracker.is_auth_failure_allowed(ip).await {
                return Err(ApiAuthError::RateLimited {
                    retry_after_seconds: RATE_LIMIT_WINDOW.as_secs(),
                });
            }
        }

        // 静态 API key 优先：命中即返回，行为与历史版本完全一致。
        match self.authenticate_api_key(headers, client_ip).await {
            Ok(identity) => Ok(identity),
            Err(error) => {
                // 只有请求没显式携带 x-api-key 时才回落 session token：
                // 带 x-api-key 的请求明硬件是静态 key 意图，不允许被 session token 顶替，
                // 否则一个无效 key 就能把限流桶和失败计数都跳过。
                if headers.get(API_KEY_HEADER).is_none() {
                    if let Some(identity) = self.identity_for_session(headers).await {
                        return Ok(identity);
                    }
                }
                Err(error)
            }
        }
    }

    /// Resolve a REST identity from an operator session token, honouring expiry.
    ///
    /// Returns `None` when no token is present, the header is malformed, the
    /// token is unknown, or the session has exceeded the TTL / idle timeout.
    async fn identity_for_session(&self, headers: &HeaderMap) -> Option<ApiIdentity> {
        let auth = self.auth_service.as_ref()?;
        let token = session_token(headers).ok()?;
        let session = auth.session_for_token(&token).await?;

        // session_for_token 只做恒定时间查找，不校验过期；这里必须显式补齐，
        // 否则已过期的 token 会被当成永久有效凭证。
        if session.expiry_at(Instant::now(), &auth.session_policy()).is_some() {
            debug!(username = %session.username, "rejected expired session token on rest api");
            return None;
        }

        Some(ApiIdentity {
            key_id: session.username,
            role: session.role,
            auth_method: AuthMethod::SessionToken,
        })
    }

    /// Authenticate against the static API-key store (the historical behaviour).
    async fn authenticate_api_key(
        &self,
        headers: &HeaderMap,
        client_ip: Option<IpAddr>,
    ) -> Result<ApiIdentity, ApiAuthError> {
        if !self.enabled() {
            return Err(ApiAuthError::Disabled);
        }

        let presented_key = match key::extract_api_key(headers) {
            Ok(k) => k,
            Err(
                error @ (ApiAuthError::MissingApiKey | ApiAuthError::InvalidAuthorizationHeader),
            ) => {
                self.check_rate_limit(&rate_limit_subject_for_failed_auth(client_ip, &error))
                    .await?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };

        let presented_key_digest = hash_api_key(&self.key_hash_secret, &presented_key);
        let rate_limit_subject = RateLimitSubject::PresentedCredential(presented_key_digest);

        self.check_rate_limit(&rate_limit_subject).await?;

        match Self::lookup_key_ct(&self.keys, &presented_key_digest) {
            Some(identity) => {
                if let Some(ip) = client_ip {
                    self.auth_failure_tracker.record_auth_success(ip).await;
                }
                Ok(identity)
            }
            None => {
                if let Some(ip) = client_ip {
                    self.auth_failure_tracker.record_auth_failure(ip).await;
                }
                Err(ApiAuthError::InvalidApiKey)
            }
        }
    }

    /// 用「直接传入的 key 字符串」完成认证，供非 HTTP 入口复用。
    ///
    /// 屏幕 WebSocket 的首帧认证就是这样一个入口：WebView2 的
    /// `new WebSocket()` 不能设置 `X-API-Key` 请求头，只能把 key 放在首帧
    /// JSON 里。这里复用与 REST 完全相同的哈希、恒定时间比较和限流逻辑，
    /// 避免再写一套容易走样的校验。
    ///
    /// 与 [`Self::authenticate_api_key`] 的差异只有两点：
    /// - 不解析请求头，调用方已把 key 取出来；
    /// - 没有客户端 IP，因此不参与按 IP 的失败计数。
    ///
    /// # Errors
    ///
    /// 未配置 API key、传入空字符串、命中限流或 key 不匹配时返回
    /// [`ApiAuthError`]。
    pub async fn authenticate_api_key_value(
        &self,
        presented_key: &str,
    ) -> Result<ApiIdentity, ApiAuthError> {
        if !self.enabled() {
            return Err(ApiAuthError::Disabled);
        }

        let presented_key = presented_key.trim();
        if presented_key.is_empty() {
            return Err(ApiAuthError::MissingApiKey);
        }

        let presented_key_digest = hash_api_key(&self.key_hash_secret, presented_key);
        let rate_limit_subject = RateLimitSubject::PresentedCredential(presented_key_digest);

        // 限流放在查表之前：与 REST 路径保持同一顺序，避免限流前后耗时差异
        // 变成可观测的 key 存在性侧信道。
        self.check_rate_limit(&rate_limit_subject).await?;

        Self::lookup_key_ct(&self.keys, &presented_key_digest).ok_or(ApiAuthError::InvalidApiKey)
    }

    /// Look up an [`ApiIdentity`] by digest using a constant-time comparison.
    ///
    /// Every entry in `keys` is always visited regardless of whether a match is
    /// found, so the duration of this function does not reveal whether (or at
    /// which index) a matching digest exists.
    fn lookup_key_ct(
        keys: &[(ApiKeyDigest, ApiIdentity)],
        digest: &ApiKeyDigest,
    ) -> Option<ApiIdentity> {
        let mut found: Option<ApiIdentity> = None;
        for (stored, identity) in keys {
            // ConstantTimeEq never short-circuits on the first differing byte.
            if stored.0.ct_eq(&digest.0).into() {
                found = Some(identity.clone());
            }
        }
        found
    }

    async fn check_rate_limit(&self, subject: &RateLimitSubject) -> Result<(), ApiAuthError> {
        if self.rate_limit.disabled() {
            return Ok(());
        }

        let mut windows = self.windows.lock().await;
        let now = Instant::now();
        prune_expired_rate_limit_windows(&mut windows, now);
        let window = windows.entry(subject.clone()).or_default();

        if now.duration_since(window.started_at) >= RATE_LIMIT_WINDOW {
            window.started_at = now;
            window.request_count = 0;
        }

        if window.request_count >= self.rate_limit.requests_per_minute {
            return Err(ApiAuthError::RateLimited {
                retry_after_seconds: RATE_LIMIT_WINDOW.as_secs(),
            });
        }

        window.request_count += 1;
        Ok(())
    }
}

/// Errors raised while authenticating or authorizing REST API requests.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ApiAuthError {
    /// The REST API is mounted but no keys are configured.
    #[error("rest api is not configured")]
    Disabled,
    /// No API key was provided.
    #[error("missing api key")]
    MissingApiKey,
    /// The authorization header was malformed.
    #[error("invalid authorization header")]
    InvalidAuthorizationHeader,
    /// The API key was not recognized.
    #[error("invalid api key")]
    InvalidApiKey,
    /// The API key lacks the required permission.
    #[error("api key role `{role:?}` lacks `{required}` permission")]
    PermissionDenied {
        /// The role granted to the API key.
        role: OperatorRole,
        /// The required permission label.
        required: &'static str,
    },
    /// The rate limit was exceeded for the current key.
    #[error("rate limit exceeded")]
    RateLimited {
        /// Suggested retry interval in seconds.
        retry_after_seconds: u64,
    },
    /// The authentication middleware was not installed on this route.
    #[error("rest api middleware not configured for route")]
    MissingIdentity,
}

impl IntoResponse for ApiAuthError {
    fn into_response(self) -> Response {
        match self {
            Self::Disabled => json_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_disabled",
                self.to_string(),
            ),
            Self::MissingApiKey => {
                json_error_response(StatusCode::UNAUTHORIZED, "missing_api_key", self.to_string())
            }
            Self::InvalidAuthorizationHeader => json_error_response(
                StatusCode::UNAUTHORIZED,
                "invalid_authorization_header",
                self.to_string(),
            ),
            Self::InvalidApiKey => {
                json_error_response(StatusCode::UNAUTHORIZED, "invalid_api_key", self.to_string())
            }
            Self::PermissionDenied { .. } => {
                json_error_response(StatusCode::FORBIDDEN, "forbidden", self.to_string())
            }
            Self::RateLimited { retry_after_seconds } => {
                let mut response = json_error_response(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    self.to_string(),
                );
                if let Ok(value) = retry_after_seconds.to_string().parse() {
                    response.headers_mut().insert(RETRY_AFTER, value);
                }
                response
            }
            Self::MissingIdentity => json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "missing_identity",
                self.to_string(),
            ),
        }
    }
}

// ── Auth middleware and helpers ──────────────────────────────────────────────

#[instrument(skip(api, request, next))]
pub(crate) async fn api_auth_middleware(
    State(api): State<ApiRuntime>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiAuthError> {
    let identity = api.authenticate(request.headers(), client_ip(&request)).await?;
    let credential = match identity.auth_method {
        AuthMethod::ApiKey => {
            extract_api_key(request.headers()).ok().map(SessionCredential::ApiKey)
        }
        AuthMethod::SessionToken => {
            session_token(request.headers()).ok().map(SessionCredential::Session)
        }
    };

    debug!(key_id = %identity.key_id, role = ?identity.role, "authenticated rest api request");
    request.extensions_mut().insert(identity);
    if let Some(credential) = credential {
        request.extensions_mut().insert(credential);
    }

    Ok(next.run(request).await)
}

fn client_ip(request: &Request) -> Option<IpAddr> {
    use std::net::SocketAddr;
    request.extensions().get::<ConnectInfo<SocketAddr>>().map(|connect_info| connect_info.0.ip())
}

#[cfg(test)]
mod tests {
    use super::key::ApiKeyDigest;
    use super::rate_limit::{ApiRateLimit, RATE_LIMIT_WINDOW, RateLimitSubject, RateLimitWindow};
    use super::*;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    fn make_digest(byte: u8) -> ApiKeyDigest {
        ApiKeyDigest([byte; 32])
    }

    fn make_identity(key_id: &str) -> ApiIdentity {
        ApiIdentity {
            key_id: key_id.to_owned(),
            role: OperatorRole::Analyst,
            auth_method: AuthMethod::ApiKey,
        }
    }

    fn test_api_runtime(requests_per_minute: u32) -> ApiRuntime {
        ApiRuntime {
            key_hash_secret: Arc::new(
                generate_key_hash_secret().expect("rng should work in tests"),
            ),
            keys: Arc::new(Vec::new()),
            rate_limit: ApiRateLimit { requests_per_minute },
            windows: Arc::new(Mutex::new(BTreeMap::new())),
            auth_failure_tracker: AuthFailureTracker::new(),
            auth_service: None,
            ai: Arc::new(AiRuntime::disabled()),
        }
    }

    fn test_ip(last_octet: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last_octet))
    }

    // ---- lookup_key_ct unit tests ----

    #[test]
    fn lookup_key_ct_returns_matching_identity() {
        let keys = vec![
            (make_digest(0xAA), make_identity("key-a")),
            (make_digest(0xBB), make_identity("key-b")),
        ];
        let result = ApiRuntime::lookup_key_ct(&keys, &make_digest(0xBB));
        assert_eq!(result.expect("unwrap").key_id, "key-b");
    }

    #[test]
    fn lookup_key_ct_returns_none_for_unknown_digest() {
        let keys = vec![(make_digest(0xAA), make_identity("key-a"))];
        let result = ApiRuntime::lookup_key_ct(&keys, &make_digest(0xFF));
        assert!(result.is_none());
    }

    #[test]
    fn lookup_key_ct_returns_none_for_empty_key_list() {
        let result = ApiRuntime::lookup_key_ct(&[], &make_digest(0x01));
        assert!(result.is_none());
    }

    #[test]
    fn lookup_key_ct_scans_all_entries_and_returns_last_match() {
        let digest = make_digest(0x42);
        let keys = vec![(digest, make_identity("first")), (digest, make_identity("second"))];
        let result = ApiRuntime::lookup_key_ct(&keys, &digest);
        assert_eq!(result.expect("unwrap").key_id, "second");
    }

    // ---- rate_limiting_prunes_expired_windows unit test ----

    #[tokio::test]
    async fn rate_limiting_prunes_expired_windows_for_inactive_keys() {
        let secret = Arc::new(generate_key_hash_secret().expect("rng should work in tests"));
        let api = ApiRuntime {
            key_hash_secret: Arc::clone(&secret),
            keys: Arc::new(Vec::new()),
            rate_limit: ApiRateLimit { requests_per_minute: 60 },
            windows: Arc::new(Mutex::new(BTreeMap::from([
                (
                    RateLimitSubject::MissingApiKey,
                    RateLimitWindow {
                        started_at: Instant::now() - RATE_LIMIT_WINDOW - Duration::from_secs(1),
                        request_count: 1,
                    },
                ),
                (
                    RateLimitSubject::InvalidAuthorizationHeader,
                    RateLimitWindow { started_at: Instant::now(), request_count: 1 },
                ),
            ]))),
            auth_failure_tracker: AuthFailureTracker::new(),
            auth_service: None,
            ai: Arc::new(AiRuntime::disabled()),
        };

        api.check_rate_limit(&RateLimitSubject::PresentedCredential(hash_api_key(
            &secret, "new-key",
        )))
        .await
        .expect("rate limit should allow request");

        let windows = api.windows.lock().await;
        assert!(!windows.contains_key(&RateLimitSubject::MissingApiKey));
        assert!(windows.contains_key(&RateLimitSubject::InvalidAuthorizationHeader));
        assert!(windows.contains_key(&RateLimitSubject::PresentedCredential(hash_api_key(
            &secret, "new-key"
        ))));
        assert_eq!(windows.len(), 2);
    }

    // ---- Unit tests for check_rate_limit ----

    #[tokio::test]
    async fn rate_limit_allows_requests_under_limit() {
        let api = test_api_runtime(10);
        let subject = RateLimitSubject::ClientIp(test_ip(1));

        for _ in 0..10 {
            assert!(api.check_rate_limit(&subject).await.is_ok());
        }
    }

    #[tokio::test]
    async fn rate_limit_blocks_at_limit() {
        let api = test_api_runtime(3);
        let subject = RateLimitSubject::ClientIp(test_ip(2));

        for _ in 0..3 {
            api.check_rate_limit(&subject).await.expect("should be allowed");
        }

        let err = api.check_rate_limit(&subject).await.expect_err("expected Err");
        assert!(
            matches!(err, ApiAuthError::RateLimited { retry_after_seconds: 60 }),
            "4th request must be rate-limited, got {err:?}"
        );
    }

    #[tokio::test]
    async fn rate_limit_disabled_allows_everything() {
        let api = test_api_runtime(0);
        let subject = RateLimitSubject::ClientIp(test_ip(3));

        for _ in 0..100 {
            assert!(api.check_rate_limit(&subject).await.is_ok());
        }
    }

    #[tokio::test]
    async fn rate_limit_window_expiry_resets_count() {
        let api = test_api_runtime(2);
        let subject = RateLimitSubject::ClientIp(test_ip(4));

        for _ in 0..2 {
            api.check_rate_limit(&subject).await.expect("should be allowed");
        }
        assert!(api.check_rate_limit(&subject).await.is_err());

        {
            let mut windows = api.windows.lock().await;
            if let Some(w) = windows.get_mut(&subject) {
                w.started_at = Instant::now() - RATE_LIMIT_WINDOW - Duration::from_secs(1);
            }
        }

        assert!(
            api.check_rate_limit(&subject).await.is_ok(),
            "request must be allowed after window expiry"
        );

        let windows = api.windows.lock().await;
        let w = windows.get(&subject).expect("window must exist");
        assert_eq!(w.request_count, 1, "request count must be 1 after window reset");
    }

    #[tokio::test]
    async fn rate_limit_different_subjects_are_independent() {
        let api = test_api_runtime(1);
        let subject_a = RateLimitSubject::ClientIp(test_ip(5));
        let subject_b = RateLimitSubject::ClientIp(test_ip(6));

        api.check_rate_limit(&subject_a).await.expect("first request for A");
        assert!(api.check_rate_limit(&subject_a).await.is_err(), "A must be rate-limited");

        assert!(api.check_rate_limit(&subject_b).await.is_ok(), "B must be independent");
    }

    #[tokio::test]
    async fn two_api_keys_from_same_ip_do_not_share_rate_limit_bucket() {
        let api = test_api_runtime(2);
        let key_a = RateLimitSubject::PresentedCredential(make_digest(0xAA));
        let key_b = RateLimitSubject::PresentedCredential(make_digest(0xBB));

        for _ in 0..2 {
            api.check_rate_limit(&key_a).await.expect("key A should be allowed");
        }
        assert!(
            api.check_rate_limit(&key_a).await.is_err(),
            "key A must be rate-limited after exhausting its quota"
        );

        for _ in 0..2 {
            api.check_rate_limit(&key_b)
                .await
                .expect("key B must not be affected by key A's exhausted quota");
        }
        assert!(
            api.check_rate_limit(&key_b).await.is_err(),
            "key B must be rate-limited after exhausting its own quota"
        );
    }
}
