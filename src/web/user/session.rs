//! Session endpoints: login, logout, `me` and password change.

use crate::auth::{Auth, AuthError};
use crate::entity::user;
use crate::web::app_password::{require_session, validate_account_password};
use crate::web::{ApiError, AppState, ErrorResponse, forbidden, internal, message, not_found};
use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, header},
    response::IntoResponse,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use utoipa::ToSchema;
use uuid::Uuid;

/// Login request payload
#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub username: String,
    #[schema(value_type = String)]
    pub password: SecretString,
}

/// Login response
///
/// The session token itself is never returned in the body (issue #10) — it's
/// only ever carried in the HttpOnly `session_token` cookie set alongside
/// this response, so it stays out of reach of any XSS-injected JavaScript.
#[derive(Debug, Serialize, ToSchema)]
pub struct LoginResponse {
    pub expires_in_days: i64,
}

/// Change password request
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    #[schema(value_type = String)]
    pub password: SecretString,
}

/// Change password handler
/// POST /api/user/{id}/password
#[utoipa::path(
    post,
    path = "/api/user/{id}/password",
    tag = "user",
    params(("id" = Uuid, Path, description = "User ID")),
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Password changed successfully"),
        (status = 400, description = "Password too short or app-password shaped", body = ErrorResponse),
        (status = 403, description = "Permission denied or app-password auth", body = ErrorResponse),
        (status = 404, description = "User not found", body = ErrorResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn change_password_handler(
    auth: Auth,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ChangePasswordRequest>,
) -> Result<impl IntoResponse, AuthOrApiError> {
    // Check permission: user can change own password, admin can change any
    // — but never from an app password (ADR 0014).
    require_session(&auth)?;
    if auth.user.id != id && !auth.user.admin {
        return Err(AuthOrApiError::Api(forbidden("Permission denied")));
    }
    validate_account_password(&payload.password)?;

    // Find user
    let user = user::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .ok_or_else(|| not_found("User", id))?;

    // Update password
    let mut active_user: user::ActiveModel = user.into();
    active_user.password = Set(Auth::hash_password(payload.password.expose_secret())
        .await
        .map_err(|_| AuthOrApiError::Api(internal("Failed to hash password")))?);
    active_user.update(&state.db).await?;

    // Revoke all existing sessions for this user so stolen/old credentials
    // can no longer be used after a password rotation. (H15)
    Auth::revoke_all_tokens_by_user_id(id, &state.db)
        .await
        .map_err(|_| AuthOrApiError::Api(internal("Failed to revoke sessions")))?;

    Ok(message("Password changed successfully"))
}

/// Login endpoint - accepts JSON payload with username/password
/// POST /api/user/login
#[utoipa::path(
    post,
    path = "/api/user/login",
    tag = "user",
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Login successful", body = LoginResponse),
        (status = 401, description = "Invalid credentials", body = ErrorResponse),
        (status = 403, description = "User disabled", body = ErrorResponse),
        (status = 429, description = "Too many attempts (see Retry-After)", body = ErrorResponse),
    )
)]
pub(super) async fn login_handler(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(payload): Json<LoginRequest>,
) -> Result<impl IntoResponse, AuthOrApiError> {
    // Extract user agent from headers
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let trust_forwarded_headers = crate::config::Config::get().trust_forwarded_headers;
    let ip_address = crate::auth::resolve_ip_address(&headers, Some(peer), trust_forwarded_headers);

    // M1: throttle login brute-force / credential stuffing per client IP. The
    // check runs *before* authentication and counts the attempt either way, so
    // a flood of guesses keeps the window hot until it elapses. An unknown IP
    // (no peer, no trusted forwarded header) is bucketed under "unknown" so it
    // is still throttled rather than bypassed.
    let ip_key = ip_address.as_deref().unwrap_or("unknown");
    if !crate::web::rate_limit::login_limiter().check(ip_key) {
        return Err(AuthOrApiError::Api(crate::web::rate_limited(
            crate::web::rate_limit::login_limiter().window().as_secs(),
        )));
    }

    // Authenticate user (Argon2 off the runtime, failures rate-limited per
    // IP and username — ADR 0013).
    let auth = crate::auth::basic::authenticate(
        &state.db,
        &payload.username,
        payload.password.expose_secret(),
        ip_address.as_deref(),
    )
    .await
    .map(Auth::new)
    .map_err(AuthOrApiError::Auth)?;

    // Create token with user agent and IP address
    let config = crate::config::Config::get();
    let token = auth
        .create_token(&state.db, user_agent, ip_address)
        .await
        .map_err(|_| AuthOrApiError::Api(internal("Failed to create token")))?;

    // Build Set-Cookie header for HttpOnly session cookie. This is the only
    // place the raw token is ever sent to the client (issue #10) — it never
    // appears in the JSON body.
    let max_age = config.token_expiration_days * 24 * 60 * 60;
    let secure_flag = if config.base_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let cookie_value = format!(
        "session_token={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        token, max_age, secure_flag
    );

    Ok((
        [(header::SET_COOKIE, cookie_value)],
        Json(LoginResponse {
            expires_in_days: config.token_expiration_days,
        }),
    ))
}

/// Logout endpoint - revokes the current session token and clears the cookie
/// POST /api/user/logout
#[utoipa::path(
    post,
    path = "/api/user/logout",
    tag = "user",
    responses(
        (status = 200, description = "Logged out successfully"),
    )
)]
pub(super) async fn logout_handler(
    mut parts: axum::http::request::Parts,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    if let Some(token) = crate::auth::extract_token(&mut parts).await {
        // Best-effort: an already-expired/invalid token isn't an error here.
        let _ = Auth::revoke_token(&token, &state.db).await;
    }

    let cookie_value = "session_token=; HttpOnly; SameSite=Strict; Path=/api; Max-Age=0";

    (
        [(header::SET_COOKIE, cookie_value)],
        message("Logged out successfully"),
    )
}

/// Current-user summary returned by `GET /api/user/me`.
#[derive(Debug, Serialize, ToSchema)]
pub struct MeResponse {
    pub id: Uuid,
    pub username: String,
    pub name: String,
    pub admin: bool,
}

/// Me endpoint - returns current user info
/// GET /api/user/me
#[utoipa::path(
    get,
    path = "/api/user/me",
    tag = "user",
    responses(
        (status = 200, description = "Current user info", body = MeResponse),
    ),
    security(("bearer" = []))
)]
pub(super) async fn me_handler(auth: Auth) -> Json<MeResponse> {
    Json(MeResponse {
        id: auth.user.id,
        username: auth.user.username,
        name: auth.user.name,
        admin: auth.user.admin,
    })
}

// ---------------------------------------------------------------------------
// Local error wrapper: handlers that authenticate via username/password must
// return `AuthError` directly (it carries the WWW-Authenticate header on 401),
// while everything else uses `ApiError`. This enum picks either.
// ---------------------------------------------------------------------------

pub(super) enum AuthOrApiError {
    Auth(AuthError),
    Api(ApiError),
}

impl IntoResponse for AuthOrApiError {
    fn into_response(self) -> axum::response::Response {
        match self {
            AuthOrApiError::Auth(e) => e.into_response(),
            AuthOrApiError::Api(e) => e.into_response(),
        }
    }
}

impl From<sea_orm::DbErr> for AuthOrApiError {
    fn from(e: sea_orm::DbErr) -> Self {
        Self::Api(ApiError::Db(e))
    }
}

impl From<ApiError> for AuthOrApiError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}
