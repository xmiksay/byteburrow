//! Authentication on the Nextcloud-compatible surface (ADR 0017 decision 3):
//! HTTP Basic with the username and an **app password** (ADR 0014) only.
//! An account password is refused — the app gets an app password from
//! Login Flow v2 — and counts as a failed attempt in the ADR 0013 buckets,
//! like any other failure; a full bucket turns the 401 into 429. App
//! passwords are looked up on every request, so a revoked one fails on the
//! next request.

use axum::{
    RequestPartsExt,
    extract::FromRequestParts,
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Basic},
};
use std::sync::Arc;

use crate::auth::{Auth, AuthError, app_password, client_ip};
use crate::web::rate_limit::auth_failure_limiter;
use crate::web::{ApiError, AppState, ErrorResponse, forbidden};

/// Why an account password is refused here.
const APP_PASSWORD_ONLY: &str =
    "Sign in through the app (Login Flow) to get an app password; account passwords are refused";

/// The caller of a Nextcloud route, authenticated with an app password.
pub struct NcAuth(pub Auth);

impl FromRequestParts<Arc<AppState>> for NcAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let ip = client_ip(parts).await;
        let Ok(TypedHeader(Authorization(basic))) =
            parts.extract::<TypedHeader<Authorization<Basic>>>().await
        else {
            return Err(unauthorized("Missing authentication credentials"));
        };
        let limiter = auth_failure_limiter();
        let (username, password) = (basic.username(), basic.password());
        if !app_password::is_app_password(password) {
            return Err(
                match app_password::reject(limiter, ip.as_deref(), Some(username)) {
                    AuthError::InvalidCredentials => unauthorized(APP_PASSWORD_ONLY),
                    other => other.into_response(),
                },
            );
        }
        let user = app_password::authenticate_with(
            &state.db,
            limiter,
            Some(username),
            password,
            ip.as_deref(),
        )
        .await
        .map_err(|e| match e {
            AuthError::InvalidCredentials => unauthorized("Invalid credentials"),
            other => other.into_response(),
        })?;
        Ok(Self(Auth {
            user,
            via_app_password: true,
        }))
    }
}

impl NcAuth {
    /// The `{user}` of a URL must be the authenticated user.
    pub fn require_user(&self, url_user: &str) -> Result<(), ApiError> {
        if self.0.user.username == url_user {
            Ok(())
        } else {
            Err(forbidden("The URL names another user"))
        }
    }
}

/// 401 with a Basic challenge, so the client asks for credentials again.
fn unauthorized(msg: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Basic realm=\"ByteBurrow\"")],
        axum::Json(ErrorResponse {
            error: msg.to_string(),
        }),
    )
        .into_response()
}
