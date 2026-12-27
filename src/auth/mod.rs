pub mod app_password;
pub mod basic;

use crate::entity::{group, token, user};
use axum::{
    RequestPartsExt,
    extract::{ConnectInfo, FromRequestParts, OptionalFromRequestParts},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Bearer},
};
use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};
use std::net::SocketAddr;
use std::sync::Arc;

use crate::web::AppState;

// ============================================================================
// Error Types
// ============================================================================

#[derive(Debug)]
pub enum AuthError {
    InvalidToken,
    TokenExpired,
    InvalidCredentials,
    MissingCredentials,
    UserDisabled,
    /// Generating a fresh random token failed (RNG unavailable).
    TokenGenerationFailed,
    /// Hashing a password with Argon2id failed.
    PasswordHashFailed,
    /// Too many failed password attempts for this client IP or username
    /// (429 + `Retry-After`, ADR 0013).
    RateLimited {
        retry_after_secs: u64,
    },
    DbError(sea_orm::DbErr),
}

impl From<sea_orm::DbErr> for AuthError {
    fn from(err: sea_orm::DbErr) -> Self {
        AuthError::DbError(err)
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AuthError::RateLimited { retry_after_secs } => {
                return crate::web::rate_limited(retry_after_secs).into_response();
            }
            AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "Invalid credentials"),
            AuthError::InvalidToken => (StatusCode::UNAUTHORIZED, "Invalid token"),
            AuthError::TokenExpired => (StatusCode::UNAUTHORIZED, "Token expired"),
            AuthError::MissingCredentials => (
                StatusCode::UNAUTHORIZED,
                "Missing authentication credentials",
            ),
            AuthError::UserDisabled => (StatusCode::FORBIDDEN, "User account is disabled"),
            AuthError::TokenGenerationFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to generate token",
            ),
            AuthError::PasswordHashFailed => {
                (StatusCode::INTERNAL_SERVER_ERROR, "Failed to hash password")
            }
            AuthError::DbError(e) => {
                tracing::error!("Database error during authentication: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, "Database error")
            }
        };

        if status == StatusCode::UNAUTHORIZED {
            (
                status,
                [(
                    axum::http::header::WWW_AUTHENTICATE,
                    "Basic realm=\"Cloud\"",
                )],
                axum::Json(crate::web::ErrorResponse {
                    error: message.to_string(),
                }),
            )
                .into_response()
        } else {
            (
                status,
                axum::Json(crate::web::ErrorResponse {
                    error: message.to_string(),
                }),
            )
                .into_response()
        }
    }
}

/// Extractor for Basic Auth and Bearer Token
impl FromRequestParts<Arc<AppState>> for Auth {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        // Extract user agent from headers
        let user_agent = parts
            .headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let peer = parts
            .extract::<ConnectInfo<SocketAddr>>()
            .await
            .ok()
            .map(|ConnectInfo(addr)| addr);
        let trust_forwarded_headers = crate::config::Config::get().trust_forwarded_headers;
        let ip_address = resolve_ip_address(&parts.headers, peer, trust_forwarded_headers);

        // Credentials in the Authorization header that need the DB first:
        // Basic (app password or account password) and a Bearer app password.
        if let Some(auth) =
            app_password::authenticate_header(parts, &state.db, ip_address.as_deref()).await?
        {
            return Ok(auth);
        }
        let token = extract_token(parts)
            .await
            .ok_or(AuthError::MissingCredentials)?;
        Self::from_token(&token, &state.db, user_agent, ip_address).await
    }
}

/// `Option<Auth>`: any rejection (missing or invalid credentials) means an
/// anonymous request — the handler (e.g. public share access) decides.
impl OptionalFromRequestParts<Arc<AppState>> for Auth {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(
            <Self as FromRequestParts<_>>::from_request_parts(parts, state)
                .await
                .ok(),
        )
    }
}

/// Try the non-DB credential sources in priority order and return the first
/// token string found, or `None` when no credentials are present.
///
/// Sources checked (in order):
///   1. `Authorization: Bearer <token>` header
///   2. `session_token=<...>` cookie
///
/// (Authorization-header credentials that need the DB — Basic, or a Bearer
/// app password — are resolved first by [`app_password::authenticate_header`].)
///
/// `?token=` query parameters are deliberately *not* accepted: URLs are logged
/// by proxies/servers and leak into `Referer` headers, browser history, and
/// bookmarks, so a query-borne token is a token-leakage vector (issue #36).
pub(crate) async fn extract_token(parts: &mut Parts) -> Option<String> {
    // 1. Bearer token in Authorization header.
    if let Ok(TypedHeader(Authorization(bearer))) =
        parts.extract::<TypedHeader<Authorization<Bearer>>>().await
    {
        return Some(bearer.token().to_string());
    }

    // 2. Cookie: session_token=...
    if let Some(cookie_header) = parts.headers.get(axum::http::header::COOKIE)
        && let Ok(cookies) = cookie_header.to_str()
    {
        for cookie in cookies.split(';') {
            let cookie = cookie.trim();
            if let Some(token_value) = cookie.strip_prefix("session_token=") {
                return Some(token_value.trim().to_string());
            }
        }
    }

    None
}

/// Resolve the client IP to record for logging/auditing purposes.
///
/// `X-Forwarded-For` / `X-Real-IP` are only trusted when
/// `trust_forwarded_headers` (config-driven at the call site) is `true` —
/// i.e. a reverse proxy is known to set them itself — otherwise any client
/// could spoof the IP recorded against their own session by sending these
/// headers directly. Falls back to the real TCP peer address from
/// `ConnectInfo`.
pub(crate) fn resolve_ip_address(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    trust_forwarded_headers: bool,
) -> Option<String> {
    if trust_forwarded_headers {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .or_else(|| headers.get("x-real-ip").and_then(|v| v.to_str().ok()))
            .map(|s| s.trim().to_string());
        if forwarded.is_some() {
            return forwarded;
        }
    }

    peer.map(|addr| addr.ip().to_string())
}

// ============================================================================
// Auth Core
// ============================================================================

pub struct Auth {
    pub user: user::Model,
    /// Authenticated with an app password (ADR 0014): data access only, no
    /// credential or admin management — see `app_password::require_session`.
    pub via_app_password: bool,
}

impl Auth {
    /// Keyed hash (HMAC-SHA256 under the token subkey derived from
    /// `BYTEBURROW__SECRET_KEY`) of a high-entropy credential — session
    /// tokens and app passwords are stored and looked up by this value, never
    /// in plaintext. (Share tokens are share identifiers, stored plain —
    /// ADR 0016.)
    /// Not for passwords — see [`Auth::hash_password`].
    pub fn hash_token(token: &str) -> String {
        crate::config::Config::get().secret_key.hash_token(token)
    }

    /// Hash a password with Argon2id and a fresh per-user random salt,
    /// returning a self-describing PHC string (algorithm + params + salt +
    /// hash all encoded together).
    pub fn hash_password(password: &str) -> Result<String, AuthError> {
        use argon2::Argon2;
        use argon2::password_hash::PasswordHasher;

        // Fresh 16-byte salt from the OS RNG (`getrandom` feature).
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|_| AuthError::PasswordHashFailed)
    }

    /// Create Auth from a user model
    pub fn new(user: user::Model) -> Self {
        Self {
            user,
            via_app_password: false,
        }
    }

    // ------------------------------------------------------------------------
    // Authentication Methods
    // ------------------------------------------------------------------------

    /// Authenticate using raw token string
    pub async fn from_token<C: ConnectionTrait>(
        token: &str,
        db: &C,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> Result<Self, AuthError> {
        let token_hash = Self::hash_token(token);

        let token = token::Entity::find_by_id(token_hash)
            .one(db)
            .await?
            .ok_or(AuthError::InvalidToken)?;

        // Check if token is expired
        if token.expires_at < Utc::now() {
            return Err(AuthError::TokenExpired);
        }

        let user = user::Entity::find_by_id(token.user_id)
            .one(db)
            .await?
            .ok_or(AuthError::InvalidToken)?;

        if !user.enabled {
            return Err(AuthError::UserDisabled);
        }

        // Update last activity timestamp, user agent, and IP address
        let mut active_token: token::ActiveModel = token.into();
        active_token.last_activity = Set(Some(Utc::now()));
        active_token.user_agent = Set(user_agent);
        active_token.ip_address = Set(ip_address);
        active_token.update(db).await?;

        Ok(Self::new(user))
    }

    /// Authenticate using username and password (no client IP known — the
    /// per-IP failure bucket is skipped; see [`basic::authenticate`]).
    pub async fn from_user_password<C: ConnectionTrait>(
        username: &str,
        password: &str,
        db: &C,
    ) -> Result<Self, AuthError> {
        basic::authenticate(db, username, password, None)
            .await
            .map(Self::new)
    }

    // ------------------------------------------------------------------------
    // Token Management
    // ------------------------------------------------------------------------

    /// Create a new authentication token
    pub async fn create_token<C: ConnectionTrait>(
        &self,
        db: &C,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> Result<String, AuthError> {
        let config = crate::config::Config::get();

        // KISS-7: generate `token_length` random bytes and hex-encode them,
        // giving a token of length `2 * token_length`. We previously
        // concatenated N UUIDs and truncated — a single `getrandom` fill is
        // both simpler and cryptographically sound.
        //
        // `token_length` is interpreted as the *raw* byte count to match the
        // historical effective entropy (the UUID loop produced ~32 hex chars
        // per UUID and was truncated to `token_length`, so the final token had
        // `token_length` hex chars ≈ `token_length/2` bytes of entropy). To
        // keep the generated token length equal to the configured
        // `token_length`, we produce `ceil(token_length / 2)` random bytes.
        let byte_count = config.token_length.div_ceil(2);
        let mut buf = vec![0u8; byte_count];
        // getrandom::fill writes random bytes into the buffer or returns an
        // error; on supported platforms (Linux getrandom, /dev/urandom, etc.)
        // it cannot fail in practice for non-huge sizes.
        getrandom::fill(&mut buf).map_err(|_| AuthError::TokenGenerationFailed)?;
        let raw_token = hex::encode(&buf);

        let now = Utc::now();

        let token = token::ActiveModel {
            nonce: Set(Self::hash_token(&raw_token)),
            user_id: Set(self.user.id),
            expires_at: Set(now + Duration::days(config.token_expiration_days)),
            user_agent: Set(user_agent),
            ip_address: Set(ip_address),
            last_activity: Set(Some(now)),
            created_at: Set(now),
        };

        token.insert(db).await?;

        Ok(raw_token)
    }

    /// Update the last activity timestamp for a token
    pub async fn update_token_activity<C: ConnectionTrait>(
        token_str: &str,
        db: &C,
    ) -> Result<(), AuthError> {
        let token_hash = Self::hash_token(token_str);

        let token_record = token::Entity::find_by_id(token_hash).one(db).await?;

        if let Some(token) = token_record {
            let mut active_token: token::ActiveModel = token.into();
            active_token.last_activity = Set(Some(Utc::now()));
            active_token.update(db).await?;
        }

        Ok(())
    }

    /// Revoke (delete) a token
    pub async fn revoke_token<C: ConnectionTrait>(
        token_str: &str,
        db: &C,
    ) -> Result<(), AuthError> {
        let token_hash = Self::hash_token(token_str);
        token::Entity::delete_by_id(token_hash).exec(db).await?;
        Ok(())
    }

    /// Revoke all tokens for the current user
    pub async fn revoke_all_tokens<C: ConnectionTrait>(&self, db: &C) -> Result<(), AuthError> {
        Self::revoke_all_tokens_by_user_id(self.user.id, db).await
    }

    /// Revoke all tokens for a given user id (used after a password change,
    /// which may be performed by an admin on behalf of another user).
    pub async fn revoke_all_tokens_by_user_id<C: ConnectionTrait>(
        user_id: i32,
        db: &C,
    ) -> Result<(), AuthError> {
        token::Entity::delete_many()
            .filter(token::Column::UserId.eq(user_id))
            .exec(db)
            .await?;
        Ok(())
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Check if a user exists by ID
pub async fn user_exists<C: ConnectionTrait>(user_id: i32, db: &C) -> Result<bool, sea_orm::DbErr> {
    let user = user::Entity::find_by_id(user_id).one(db).await?;
    Ok(user.is_some())
}

/// Check if a group exists by ID
pub async fn group_exists<C: ConnectionTrait>(
    group_id: i32,
    db: &C,
) -> Result<bool, sea_orm::DbErr> {
    let group = group::Entity::find_by_id(group_id).one(db).await?;
    Ok(group.is_some())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::http::Request;
    use std::sync::{Arc, Once};

    /// `Config` is a process-wide `OnceLock` — initialize it once for all
    /// tests in this binary that need `Auth::hash_token`.
    pub(crate) fn init_test_config() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let config = crate::config::Config::from_vars([
                ("BYTEBURROW__DATABASE_URL", "postgres://unused"),
                ("BYTEBURROW__SECRET_KEY", crate::config::TEST_SECRET_KEY),
            ])
            .expect("test config");
            crate::config::Config::set(Arc::new(config));
        });
    }

    #[test]
    fn hash_token_is_deterministic() {
        init_test_config();
        assert_eq!(Auth::hash_token("hello"), Auth::hash_token("hello"));
    }

    #[test]
    fn hash_token_differs_for_different_input() {
        init_test_config();
        assert_ne!(Auth::hash_token("hello"), Auth::hash_token("world"));
    }

    #[test]
    fn hash_token_is_keyed_hmac_not_plain_sha256() {
        use sha2::Digest;
        init_test_config();
        let plain = hex::encode(sha2::Sha256::digest(b"password123"));
        assert_ne!(Auth::hash_token("password123"), plain);
        assert_ne!(Auth::hash_token("password123"), "password123");
    }

    #[test]
    fn hash_password_produces_argon2id_phc_string() {
        let hash = Auth::hash_password("hunter2").expect("hashing should succeed");
        assert!(hash.starts_with("$argon2id$"));
    }

    #[test]
    fn hash_password_uses_a_fresh_salt_each_time() {
        let a = Auth::hash_password("hunter2").expect("hashing should succeed");
        let b = Auth::hash_password("hunter2").expect("hashing should succeed");
        assert_ne!(a, b);
    }

    async fn parts_for_uri(uri: &str) -> Parts {
        Request::builder().uri(uri).body(()).unwrap().into_parts().0
    }

    #[tokio::test]
    async fn extract_token_from_bearer_header() {
        let mut parts = parts_for_uri("/anything").await;
        parts.headers.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer my-bearer-token".parse().unwrap(),
        );

        assert_eq!(
            extract_token(&mut parts).await,
            Some("my-bearer-token".to_string())
        );
    }

    #[tokio::test]
    async fn extract_token_ignores_query_param() {
        // Issue #36: `?token=` is a token-leakage vector (URLs are logged by
        // proxies, leak into Referer/history/bookmarks) and is no longer an
        // accepted transport. A query-borne token alone must yield `None`.
        let mut parts = parts_for_uri("/files?foo=bar&token=abc123&baz=qux").await;

        assert_eq!(extract_token(&mut parts).await, None);
    }

    #[tokio::test]
    async fn extract_token_from_cookie() {
        let mut parts = parts_for_uri("/anything").await;
        parts.headers.insert(
            axum::http::header::COOKIE,
            "other=1; session_token=cookie-token; more=2"
                .parse()
                .unwrap(),
        );

        assert_eq!(
            extract_token(&mut parts).await,
            Some("cookie-token".to_string())
        );
    }

    #[tokio::test]
    async fn extract_token_prefers_bearer_over_query_and_cookie() {
        // The query token must be ignored, not just deprioritized.
        let mut parts = parts_for_uri("/anything?token=query-token").await;
        parts.headers.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer bearer-token".parse().unwrap(),
        );
        parts.headers.insert(
            axum::http::header::COOKIE,
            "session_token=cookie-token".parse().unwrap(),
        );

        assert_eq!(
            extract_token(&mut parts).await,
            Some("bearer-token".to_string())
        );
    }

    #[tokio::test]
    async fn extract_token_falls_back_to_cookie_when_query_token_present() {
        // A query token alongside a cookie must not win (nor be used at all).
        let mut parts = parts_for_uri("/anything?token=query-token").await;
        parts.headers.insert(
            axum::http::header::COOKIE,
            "session_token=cookie-token".parse().unwrap(),
        );

        assert_eq!(
            extract_token(&mut parts).await,
            Some("cookie-token".to_string())
        );
    }

    #[tokio::test]
    async fn extract_token_returns_none_when_absent() {
        let mut parts = parts_for_uri("/anything").await;

        assert_eq!(extract_token(&mut parts).await, None);
    }

    fn headers_with_forwarded_for(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", value.parse().unwrap());
        headers
    }

    fn peer_addr() -> SocketAddr {
        "203.0.113.7:12345".parse().unwrap()
    }

    #[test]
    fn resolve_ip_ignores_spoofed_forwarded_header_when_untrusted() {
        let headers = headers_with_forwarded_for("6.6.6.6");

        // Untrusted by default: any client-supplied X-Forwarded-For must be
        // ignored in favor of the real TCP peer address.
        assert_eq!(
            resolve_ip_address(&headers, Some(peer_addr()), false),
            Some("203.0.113.7".to_string())
        );
    }

    #[test]
    fn resolve_ip_uses_forwarded_header_when_trusted() {
        let headers = headers_with_forwarded_for("198.51.100.1, 10.0.0.1");

        assert_eq!(
            resolve_ip_address(&headers, Some(peer_addr()), true),
            Some("198.51.100.1".to_string())
        );
    }

    #[test]
    fn resolve_ip_falls_back_to_peer_when_trusted_but_header_absent() {
        let headers = HeaderMap::new();

        assert_eq!(
            resolve_ip_address(&headers, Some(peer_addr()), true),
            Some("203.0.113.7".to_string())
        );
    }

    #[test]
    fn resolve_ip_returns_none_when_no_peer_and_untrusted() {
        let headers = headers_with_forwarded_for("6.6.6.6");

        assert_eq!(resolve_ip_address(&headers, None, false), None);
    }
}
