//! Named per-device app passwords (ADR 0014).
//!
//! A DAV client (phone, laptop) gets its own revocable credential instead of
//! the account password. The token is `bbapp_` + 32 random bytes
//! (base64url, no padding); only its keyed hash (`Auth::hash_token`, ADR
//! 0009) is stored. Being high-entropy, it is verified by one indexed lookup —
//! no Argon2, no cache — so a revocation takes effect on the next request.
//!
//! Accepted only in the `Authorization` header: as the Basic-auth password
//! (with the owner's username) or as a Bearer token — never from the session
//! cookie. Failures count toward the same per-IP / per-username buckets as
//! account-password failures (ADR 0013). The resulting [`Auth`] is marked
//! `via_app_password`, which keeps it out of credential and admin management
//! (`web::app_password::require_session`).

use axum::RequestPartsExt;
use axum::http::request::Parts;
use axum_extra::TypedHeader;
use axum_extra::headers::Authorization;
use axum_extra::headers::authorization::{Basic, Bearer};
use chrono::{DateTime, Duration, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, Set,
};
use secrecy::SecretString;
use uuid::Uuid;

use super::{Auth, AuthError, basic};
use crate::entity::{app_password, user};
use crate::web::rate_limit::{RateLimiter, auth_failure_limiter};

/// Prefix that marks a credential as an app password.
pub const PREFIX: &str = "bbapp_";
const TOKEN_BYTES: usize = 32;

/// `last_used_at` is written at most this often per token, so a DAV sync
/// burst does not turn into a DB write per request.
pub const TOUCH_INTERVAL_SECS: i64 = 60;

/// Whether `credential` has the app-password shape (by prefix only).
pub fn is_app_password(credential: &str) -> bool {
    credential.starts_with(PREFIX)
}

/// Generate a fresh app-password token. The plaintext leaves the server
/// exactly once, in the create response.
pub fn generate() -> Result<SecretString, AuthError> {
    generate_with_prefix(PREFIX)
}

/// `prefix` + 32 random bytes, base64url without padding — the shape of
/// app passwords and worker tokens.
pub(crate) fn generate_with_prefix(prefix: &str) -> Result<SecretString, AuthError> {
    use base64::Engine;
    let mut buf = zeroize::Zeroizing::new([0u8; TOKEN_BYTES]);
    getrandom::fill(buf.as_mut()).map_err(|_| AuthError::TokenGenerationFailed)?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf.as_ref());
    Ok(SecretString::from(format!("{prefix}{encoded}")))
}

/// Store a new app password for `user_id`; returns the row and the plaintext
/// token (the only time it exists outside the client).
pub async fn create<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    name: String,
) -> Result<(app_password::Model, SecretString), AuthError> {
    use secrecy::ExposeSecret;
    let token = generate()?;
    let row = app_password::ActiveModel {
        user_id: Set(user_id),
        name: Set(name),
        token_hash: Set(Auth::hash_token(token.expose_secret())),
        created_at: Set(Utc::now()),
        last_used_at: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok((row, token))
}

/// Whether a token last used at `last_used` should be touched at `now`.
pub(crate) fn needs_touch(last_used: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    last_used.is_none_or(|t| now - t >= Duration::seconds(TOUCH_INTERVAL_SECS))
}

/// Authenticate the credentials in the `Authorization` header that need the
/// DB: Basic (app password or account password) and a Bearer app password.
/// `Ok(None)` when neither is present — the caller then looks for a session
/// token (Bearer or cookie).
pub async fn authenticate_header<C: ConnectionTrait>(
    parts: &mut Parts,
    db: &C,
    client_ip: Option<&str>,
) -> Result<Option<Auth>, AuthError> {
    if let Ok(TypedHeader(Authorization(basic))) =
        parts.extract::<TypedHeader<Authorization<Basic>>>().await
    {
        let (username, password) = (basic.username(), basic.password());
        if !is_app_password(password) {
            // Only a password *without* the prefix pays for Argon2.
            let user = basic::authenticate(db, username, password, client_ip).await?;
            return Ok(Some(Auth::new(user)));
        }
        let limiter = auth_failure_limiter();
        let user = authenticate_with(db, limiter, Some(username), password, client_ip).await?;
        return Ok(Some(via_app_password(user)));
    }
    if let Ok(TypedHeader(Authorization(bearer))) =
        parts.extract::<TypedHeader<Authorization<Bearer>>>().await
    {
        let limiter = auth_failure_limiter();
        if is_app_password(bearer.token()) {
            let user = authenticate_with(db, limiter, None, bearer.token(), client_ip).await?;
            return Ok(Some(via_app_password(user)));
        }
        // A worker token reaches `/api/worker/…` only (its own extractor):
        // everywhere else it is a failed credential like any other.
        if super::worker::is_worker_token(bearer.token()) {
            return Err(reject(limiter, client_ip, None));
        }
    }
    Ok(None)
}

fn via_app_password(user: user::Model) -> Auth {
    Auth {
        user,
        via_app_password: true,
    }
}

/// Resolve `token` to its enabled owner; with `username` (Basic auth) the
/// owner must also carry that username. Every rejection is 401 — a disabled
/// owner included, so a DAV client re-prompts instead of retrying — and is
/// recorded in the failure buckets; a full bucket turns it into 429.
///
/// The bucket is not consulted *before* the lookup: a device holding a valid
/// token must keep working while someone else fills the bucket, so the limit
/// only turns a failure's 401 into 429. Each attempt still costs one indexed
/// select — cheap, and guessing a 256-bit token is not a practical threat.
pub(crate) async fn authenticate_with<C: ConnectionTrait>(
    db: &C,
    limiter: &RateLimiter,
    username: Option<&str>,
    token: &str,
    client_ip: Option<&str>,
) -> Result<user::Model, AuthError> {
    let found = app_password::Entity::find()
        .filter(app_password::Column::TokenHash.eq(Auth::hash_token(token)))
        .find_also_related(user::Entity)
        .one(db)
        .await?;

    match found {
        Some((ap, Some(owner)))
            if owner.enabled && username.is_none_or(|name| name == owner.username) =>
        {
            // `last_used_at` is bookkeeping: a failed update must not reject
            // a request that presented a valid credential.
            if let Err(err) = touch(db, &ap, Utc::now()).await {
                tracing::warn!(
                    app_password_id = %ap.id,
                    ?err,
                    "failed to update last_used_at"
                );
            }
            Ok(owner)
        }
        _ => Err(reject(limiter, client_ip, username)),
    }
}

/// Record a failed credential in the per-IP (and, with `username`, the
/// per-user) failure buckets and return its rejection: 401, or 429 once a
/// bucket is full.
pub(crate) fn reject(
    limiter: &RateLimiter,
    client_ip: Option<&str>,
    username: Option<&str>,
) -> AuthError {
    let buckets = client_ip
        .map(|ip| format!("ip:{ip}"))
        .into_iter()
        .chain(username.map(|name| format!("user:{name}")));
    // Record in every bucket, then judge.
    let mut allowed = true;
    for b in buckets {
        allowed &= limiter.check(&b);
    }
    if allowed {
        AuthError::InvalidCredentials
    } else {
        AuthError::RateLimited {
            retry_after_secs: limiter.window().as_secs(),
        }
    }
}

/// Bump `last_used_at` when stale. The staleness condition is repeated in
/// the `WHERE` so concurrent requests write it once.
async fn touch<C: ConnectionTrait>(
    db: &C,
    ap: &app_password::Model,
    now: DateTime<Utc>,
) -> Result<(), AuthError> {
    if !needs_touch(ap.last_used_at, now) {
        return Ok(());
    }
    let stale_before = now - Duration::seconds(TOUCH_INTERVAL_SECS);
    app_password::Entity::update_many()
        .col_expr(app_password::Column::LastUsedAt, Expr::value(now))
        .filter(app_password::Column::Id.eq(ap.id))
        .filter(
            Condition::any()
                .add(app_password::Column::LastUsedAt.is_null())
                .add(app_password::Column::LastUsedAt.lte(stale_before)),
        )
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "app_password_tests.rs"]
mod tests;
