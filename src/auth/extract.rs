//! The `Auth` extractor: Bearer token, session cookie or Basic credentials
//! (account or app password), plus the token and client-IP helpers.

use super::{Auth, AuthError, app_password};
use axum::{
    RequestPartsExt,
    extract::{ConnectInfo, FromRequestParts, OptionalFromRequestParts},
    http::{HeaderMap, request::Parts},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Bearer},
};
use std::net::SocketAddr;
use std::sync::Arc;

use crate::web::AppState;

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

        let ip_address = client_ip(parts).await;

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

/// The client IP of a request: the TCP peer, or the forwarded header when
/// configured as trusted ([`resolve_ip_address`]).
pub(crate) async fn client_ip(parts: &mut Parts) -> Option<String> {
    let peer = parts
        .extract::<ConnectInfo<SocketAddr>>()
        .await
        .ok()
        .map(|ConnectInfo(addr)| addr);
    let trust_forwarded_headers = crate::config::Config::get().trust_forwarded_headers;
    resolve_ip_address(&parts.headers, peer, trust_forwarded_headers)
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
